//! Ordinary-chat permission boundaries for `ppm_task_*` MCP tools (`ppm-task-chat-scope.ts`).
//!
//! Pure refusal predicates: each returns `Some(reason)` when an ordinary chat (neither the
//! project's manager chat nor the PPM Assistant) is not allowed to perform an action, or `None`.
use serde_json::Value;

/// Patch fields an ordinary chat may change (`statusId` only within allowed moves).
pub(crate) const CHAT_EDITABLE_FIELDS: &[&str] = &[
    "result",
    "nextStep",
    "notes",
    "links",
    "statusId",
    "waitingOnMemberId",
];

const RULE: &str = "A chat other than the project's manager chat may change only result, next_step, notes, links and waiting_on of a task it works on, start it (To do to In progress) and move it between the In progress and Waiting groups.";

/// Whether an ordinary chat may move its task from group `from` to group `to`.
pub(crate) fn chat_may_move(from: &str, to: Option<&str>) -> bool {
    let Some(to) = to else {
        return false;
    };
    if from == "not_started" {
        return to == "active";
    }
    matches!(from, "active" | "waiting") && matches!(to, "active" | "waiting")
}

fn arg_name(field: &str) -> &str {
    match field {
        "title" => "title",
        "type" => "type",
        "statusId" => "status",
        "urgency" => "urgency",
        "importance" => "importance",
        "why" => "why",
        "nextStep" => "next_step",
        "notes" => "notes",
        "dueDate" => "due_date",
        "dueAt" => "due_at",
        "tags" => "tags",
        "assigneeMemberId" => "assignee",
        "waitingOnMemberId" => "waiting_on",
        "parentId" => "parent",
        "workingSessionId" => "working_session",
        "fields" => "fields",
        "links" => "links",
        "result" => "result",
        "snoozedUntil" => "snoozed_until",
        "snoozeUntilChange" => "snooze_until_change",
        other => other,
    }
}

fn group_words(group: &str) -> &'static str {
    match group {
        "not_started" => "Not started",
        "active" => "In progress",
        "waiting" => "Waiting",
        "closed" => "Closed",
        _ => "unknown",
    }
}

fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

fn unchanged(task: &Value, field: &str, value: &Value) -> bool {
    if field == "fields" {
        return match value {
            Value::Null => true,
            Value::Object(map) => map.iter().all(|(k, v)| &task["fields"][k] == v),
            _ => false,
        };
    }
    if field == "snoozeUntilChange" {
        return js_truthy(value) == (task["snoozeUntilChange"] == true);
    }
    &task[field] == value
}

/// Who an ordinary chat is told to ask for changes outside its scope (`askWhom`).
pub(crate) fn ask_whom(has_manager: bool) -> &'static str {
    if has_manager {
        "Ask the project's manager chat to do it (send_to_session to the chat that handed you this task)."
    } else {
        "This project has no manager chat: tell the user, who can do it in PPM."
    }
}

/// What a refused close tells an ordinary chat to do instead (`closeHint`).
pub(crate) fn close_hint(has_manager: bool) -> &'static str {
    if has_manager {
        "To have it closed, propose it: ppm_task_update with propose_close (done or dropped) and your reason. The manager chat is told, checks the work and closes it."
    } else {
        "To have it closed, propose it: ppm_task_update with propose_close (done or dropped) and your reason, and tell the user, who closes it in PPM (this project has no manager chat)."
    }
}

/// Why an ordinary chat may not write to `task` at all (`chatNotWorkingRefusal`).
pub(crate) fn chat_not_working_refusal(
    working_session_id: Option<&str>,
    caller_aliases: &[String],
    ref_str: &str,
    has_manager: bool,
) -> Option<String> {
    if let Some(ws) = working_session_id {
        if caller_aliases.iter().any(|a| a == ws) {
            return None;
        }
    }
    let who = if working_session_id.is_some() {
        "another chat works on it"
    } else {
        "the manager chat does it"
    };
    Some(format!(
        "This chat may only read {ref_str}: {who}, not this chat. A chat changes only the tasks handed to it (it may still create new ones). {}",
        ask_whom(has_manager)
    ))
}

/// Why an ordinary chat may not apply `patch` to `task` (`chatUpdateRefusal`).
pub(crate) fn chat_update_refusal(
    task: &Value,
    patch: &[(String, Value)],
    ref_str: &str,
    group_of: impl Fn(&str) -> Option<String>,
    has_manager: bool,
) -> Option<String> {
    let blocked: Vec<&str> = patch
        .iter()
        .filter(|(f, v)| !CHAT_EDITABLE_FIELDS.contains(&f.as_str()) && !unchanged(task, f, v))
        .map(|(f, _)| arg_name(f))
        .collect();
    if !blocked.is_empty() {
        return Some(format!(
            "This chat may not change {} of {ref_str}. {RULE} {}",
            blocked.join(", "),
            ask_whom(has_manager)
        ));
    }
    if let Some((_, new_status_val)) = patch.iter().find(|(f, _)| f == "statusId") {
        if let Some(new_status) = new_status_val.as_str() {
            if task["statusId"].as_str() != Some(new_status) {
                let from = task["baseGroup"].as_str().unwrap_or("not_started");
                let to = group_of(new_status);
                if !chat_may_move(from, to.as_deref()) {
                    let closing = to.as_deref() == Some("closed");
                    let move_desc = if closing {
                        "to a closed status".to_owned()
                    } else {
                        format!(
                            "from the {} group to the {} group",
                            group_words(from),
                            to.as_deref().map(group_words).unwrap_or("unknown")
                        )
                    };
                    let tail = if closing {
                        close_hint(has_manager)
                    } else {
                        ask_whom(has_manager)
                    };
                    return Some(format!(
                        "This chat may not move {ref_str} {move_desc}. {RULE} {tail}"
                    ));
                }
            }
        }
    }
    None
}

/// Why an ordinary chat may not close a task (`chatCloseRefusal`).
pub(crate) fn chat_close_refusal(ref_str: &str, has_manager: bool) -> String {
    format!(
        "Only the project's manager chat, the PPM Assistant or the user closes a task; this chat cannot close {ref_str}. {}",
        close_hint(has_manager)
    )
}

/// Why an ordinary chat may not reorder tasks (`chatReorderRefusal`).
pub(crate) fn chat_reorder_refusal(has_manager: bool) -> String {
    format!(
        "This chat may not reorder tasks: the order is the priority the manager sets. {}",
        ask_whom(has_manager)
    )
}

/// Why an ordinary chat may not update project settings (`chatProjectUpdateRefusal`).
pub(crate) fn chat_project_update_refusal(has_manager: bool) -> String {
    format!(
        "This chat may not change the project's set-up (members, statuses, fields, how often handed-off work is checked). {}",
        ask_whom(has_manager)
    )
}

/// Why an ordinary chat may not undo `entry` (`chatUndoRefusal`).
pub(crate) fn chat_undo_refusal(
    entry: &Value,
    entry_actor_live: Option<&str>,
    caller_aliases: &[String],
    has_manager: bool,
) -> Option<String> {
    let id = entry["id"].as_i64().unwrap_or(0);
    let owned = entry_actor_live.is_some_and(|sid| caller_aliases.iter().any(|a| a == sid));
    if !owned {
        let label = entry["actor"]["label"].as_str().unwrap_or("");
        return Some(format!(
            "This chat may undo only its own changes; #{id} was made by {label}. {}",
            ask_whom(has_manager)
        ));
    }
    if entry["kind"] == "created" {
        return None;
    }
    let blocked: Vec<&str> = entry["changes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["field"].as_str())
        .filter(|f| !CHAT_EDITABLE_FIELDS.contains(f))
        .collect();
    if !blocked.is_empty() {
        return Some(format!(
            "This chat may not undo #{id}: it changed {}, which only the manager chat changes. {}",
            blocked.join(", "),
            ask_whom(has_manager)
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn status_move_matrix_matches_ts() {
        assert!(chat_may_move("not_started", Some("active")));
        assert!(!chat_may_move("not_started", Some("waiting")));
        assert!(!chat_may_move("not_started", Some("closed")));
        assert!(chat_may_move("active", Some("active")));
        assert!(chat_may_move("active", Some("waiting")));
        assert!(!chat_may_move("active", Some("not_started")));
        assert!(!chat_may_move("active", Some("closed")));
        assert!(chat_may_move("waiting", Some("active")));
        assert!(chat_may_move("waiting", Some("waiting")));
        assert!(!chat_may_move("waiting", Some("closed")));
        assert!(!chat_may_move("closed", Some("active")));
        assert!(!chat_may_move("active", None));
    }

    #[test]
    fn repeated_unchanged_fields_are_permitted_while_edits_and_closed_moves_are_refused() {
        let task = json!({
            "title": "Fix login",
            "statusId": "s-todo",
            "baseGroup": "not_started",
            "urgency": "now",
            "fields": {"priority": "P0"},
            "snoozeUntilChange": false
        });
        let group = |id: &str| match id {
            "s-todo" => Some("not_started".into()),
            "s-prog" => Some("active".into()),
            "s-wait" => Some("waiting".into()),
            "s-done" => Some("closed".into()),
            _ => None,
        };
        // Repeating title + fields + moving To do -> In progress is allowed.
        let ok_patch = vec![
            ("title".into(), json!("Fix login")),
            ("fields".into(), json!({"priority": "P0"})),
            ("statusId".into(), json!("s-prog")),
        ];
        assert_eq!(chat_update_refusal(&task, &ok_patch, "alpha/1", group, true), None);

        // Changing urgency is refused.
        let bad_field = vec![("urgency".into(), json!("later"))];
        let err = chat_update_refusal(&task, &bad_field, "alpha/1", group, true).unwrap();
        assert!(err.starts_with("This chat may not change urgency of alpha/1."), "{err}");

        // Moving To do -> Waiting is refused with group names.
        let bad_move = vec![("statusId".into(), json!("s-wait"))];
        let err = chat_update_refusal(&task, &bad_move, "alpha/1", group, true).unwrap();
        assert!(err.contains("from the Not started group to the Waiting group"), "{err}");

        // Moving to closed gives propose_close hint.
        let bad_close = vec![("statusId".into(), json!("s-done"))];
        let err = chat_update_refusal(&task, &bad_close, "alpha/1", group, false).unwrap();
        assert!(err.contains("to a closed status"), "{err}");
        assert!(err.contains("propose_close"), "{err}");
        assert!(err.contains("no manager chat"), "{err}");
    }

    #[test]
    fn undo_refusal_enforces_ownership_and_editable_fields() {
        let aliases = vec!["chat-1".into()];
        let other = json!({"id": 5, "kind": "updated", "actor": {"label": "Manager alpha"}, "changes": [{"field": "notes"}]});
        let err = chat_undo_refusal(&other, Some("mgr-1"), &aliases, true).unwrap();
        assert!(err.contains("#5 was made by Manager alpha"), "{err}");

        let own_created = json!({"id": 6, "kind": "created", "actor": {"label": "Worker"}, "changes": [{"field": "title"}]});
        assert_eq!(chat_undo_refusal(&own_created, Some("chat-1"), &aliases, true), None);

        let own_notes = json!({"id": 7, "kind": "updated", "actor": {"label": "Worker"}, "changes": [{"field": "notes"}]});
        assert_eq!(chat_undo_refusal(&own_notes, Some("chat-1"), &aliases, true), None);

        let own_urgency = json!({"id": 8, "kind": "updated", "actor": {"label": "Worker"}, "changes": [{"field": "urgency"}]});
        let err = chat_undo_refusal(&own_urgency, Some("chat-1"), &aliases, true).unwrap();
        assert!(err.contains("it changed urgency"), "{err}");
    }
}
