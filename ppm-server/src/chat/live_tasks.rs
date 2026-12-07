//! The background work a chat's Claude CLI runs right now (shells, agents, monitors, workflows), as its
//! `background_tasks_changed` message reports it: each payload replaces the last. Shown in the footer's Tasks tab, each
//! with its own Stop. TS `src/shared/background-tasks.ts` (`LiveBackgroundTask`, `liveTasksFrom`).

use serde_json::{json, Map, Value};

/// The tasks of one `background_tasks_changed` payload worth showing (TS `liveTasksFrom`): well-formed entries only, and
/// none the CLI marks `ambient` (watchers and skip-transcript work, which it says hosts should not count as activity).
/// Each comes out as TS writes it: `taskId`, `taskType` (`task` when missing), `description` (empty when missing), and
/// `subagentType` / `parentTaskId` only when they are strings.
pub(crate) fn live_tasks_from(raw: &Value) -> Vec<Value> {
    let Some(list) = raw.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for t in list {
        let Some(r) = t.as_object() else { continue };
        let Some(id) = r.get("task_id").and_then(Value::as_str).filter(|s| !s.is_empty()) else { continue };
        if r.get("ambient") == Some(&Value::Bool(true)) {
            continue;
        }
        let mut task = Map::new();
        task.insert("taskId".into(), json!(id));
        task.insert("taskType".into(), json!(r.get("task_type").and_then(Value::as_str).unwrap_or("task")));
        task.insert("description".into(), json!(r.get("description").and_then(Value::as_str).unwrap_or("")));
        if let Some(s) = r.get("subagent_type").and_then(Value::as_str) {
            task.insert("subagentType".into(), json!(s));
        }
        if let Some(s) = r.get("parent_task_id").and_then(Value::as_str) {
            task.insert("parentTaskId".into(), json!(s));
        }
        out.push(Value::Object(task));
    }
    out
}

/// The frame TS's `broadcastLiveTasks` sends a session's clients, and its `ready` / `resync` replays.
pub(crate) fn frame(session_id: &str, tasks: &[Value]) -> Value {
    json!({"type": "background_tasks", "sessionId": session_id, "tasks": tasks})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_payload_keeps_well_formed_tasks_that_are_not_ambient_in_ts_shape() {
        let raw = json!([
            {"task_id": "b1", "task_type": "local_bash", "description": "sleep 600", "status": "running"},
            {"task_id": "w1", "task_type": "monitor", "description": "watch", "ambient": true},
            {"task_id": "w2", "task_type": "monitor", "ambient": "yes"},
            {"task_type": "local_bash", "description": "no id"},
            {"task_id": "", "task_type": "local_bash"},
            {"task_id": 7},
            "not an object",
            null,
            {"task_id": "a1", "task_type": "local_agent", "description": "review", "subagent_type": "code-reviewer",
             "parent_task_id": "b1"},
            {"task_id": "x1", "task_type": 3, "description": null, "subagent_type": 1, "parent_task_id": null},
        ]);
        assert_eq!(
            live_tasks_from(&raw),
            vec![
                json!({"taskId": "b1", "taskType": "local_bash", "description": "sleep 600"}),
                json!({"taskId": "w2", "taskType": "monitor", "description": ""}),
                json!({"taskId": "a1", "taskType": "local_agent", "description": "review", "subagentType": "code-reviewer",
                       "parentTaskId": "b1"}),
                json!({"taskId": "x1", "taskType": "task", "description": ""}),
            ]
        );
    }

    #[test]
    fn anything_but_a_list_is_no_tasks() {
        for raw in [json!(null), json!({}), json!("b1"), json!(3)] {
            assert!(live_tasks_from(&raw).is_empty(), "{raw}");
        }
        assert_eq!(frame("s1", &[]), json!({"type": "background_tasks", "sessionId": "s1", "tasks": []}));
    }
}
