//! `background_work` (ppm/371): what runs in the background of the open chats and what PPM did to wake them, for the
//! PPM Assistant. Read-only and asks nothing; it is not listed as free of outside text, because commands and wake
//! reasons come from chats.
//!
//! It lists, each narrowed by the optional `project` and `session_id` (a full id or its first characters):
//! - `chats`: each open chat with background work or a CLI PPM holds between turns, and why (`Chats::background_snapshot`);
//! - `memoryWaits`: the chats waiting in `memory_wait`;
//! - `watching`: the chats PPM will wake if they stay quiet (stall wakes and wait chains, `child_alerts::watch_snapshot`);
//! - `settings`: `ai.stall_wake_minutes` and `ai.wait_chain_wake_minutes` (0 = off);
//! - `wakes`: the last 100 wakes PPM sent by itself (background task ends, memory, stall, wait chain), oldest first.
use super::system_tools::{bounded_json_32k, DropFrom};
use crate::{api, Server};
use serde_json::{json, Value};

/// Whether a row's chat and project pass the filters.
fn wanted(row_session: &str, row_project: Option<&str>, session: Option<&str>, project: Option<&str>) -> bool {
    session.is_none_or(|s| row_session.starts_with(s)) && project.is_none_or(|p| row_project.is_none_or(|rp| rp == p))
}

/// The answer, from what the server holds now; `settings` is read from the database by the caller.
pub(crate) fn answer(chats: Vec<Value>, waits: Vec<Value>, watching: Vec<Value>, wakes: Vec<Value>, settings: Value, args: &Value) -> String {
    let session = args["session_id"].as_str().map(str::trim).filter(|s| !s.is_empty());
    let project = args["project"].as_str().map(str::trim).filter(|s| !s.is_empty());
    let keep = |rows: Vec<Value>, project_key: &str| -> Vec<Value> {
        rows.into_iter().filter(|r| wanted(r["sessionId"].as_str().unwrap_or(""), r[project_key].as_str(), session, project)).collect()
    };
    let chats = keep(chats, "project");
    let waits = keep(waits, "project");
    let watching = keep(watching, "project");
    // A wake names no project: with a project filter, only wakes of the chats listed above are kept.
    let listed: Vec<String> = chats.iter().chain(&waits).chain(&watching).filter_map(|r| r["sessionId"].as_str().map(str::to_owned)).collect();
    let wakes: Vec<Value> = wakes
        .into_iter()
        .filter(|w| {
            let id = w["sessionId"].as_str().unwrap_or("");
            session.is_none_or(|s| id.starts_with(s)) && (project.is_none() || listed.iter().any(|l| l == id))
        })
        .collect();
    let payload = json!({
        "settings": settings,
        "chats": chats,
        "memoryWaits": waits,
        "watching": watching,
        "wakes": wakes.clone(),
    });
    bounded_json_32k(payload, Some(("wakes", &wakes, DropFrom::Start)))
}

pub(crate) async fn call(s: &Server, args: &Value) -> Result<String, String> {
    let settings = api::db(s.clone(), |db| Ok(crate::tasks::child_alerts::wake_settings::read(db)))
        .await
        .map_err(|e| e.1)?;
    let waits: Vec<Value> = s
        .memory_waits
        .list()
        .into_iter()
        .map(|w| {
            json!({"sessionId": s.chats.canonical_of(&w.session_id), "project": w.project_name, "freeGb": w.free_gb,
                   "since": w.since, "expiresAt": w.expires_at, "note": w.note})
        })
        .collect();
    let wakes: Vec<Value> = crate::chat::background_wake::recent().iter().map(|r| r.to_json()).collect();
    Ok(answer(s.chats.background_snapshot(), waits, crate::tasks::child_alerts::watch_snapshot(), wakes, settings.to_json(), args))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows() -> (Vec<Value>, Vec<Value>, Vec<Value>, Vec<Value>) {
        let chats = vec![
            json!({"sessionId": "aaaa-1", "project": "ppm", "cliHeld": "a background task runs in it"}),
            json!({"sessionId": "bbbb-2", "project": "nxsys", "cliHeld": "kept warm between turns"}),
        ];
        let waits = vec![json!({"sessionId": "cccc-3", "project": "ppm", "freeGb": 12.0})];
        let watching = vec![json!({"sessionId": "dddd-4", "project": "ppm", "kind": "stall"})];
        let wakes = vec![
            json!({"at": 1, "sessionId": "aaaa-1", "kind": "background", "reason": "r", "outcome": "delivered"}),
            json!({"at": 2, "sessionId": "bbbb-2", "kind": "memory", "reason": "r", "outcome": "delivered"}),
        ];
        (chats, waits, watching, wakes)
    }

    #[test]
    fn everything_is_listed_without_filters() {
        let (c, w, s, k) = rows();
        let v: Value = serde_json::from_str(&answer(c, w, s, k, json!({"stallWakeMinutes": 10}), &json!({}))).unwrap();
        assert_eq!(v["chats"].as_array().unwrap().len(), 2);
        assert_eq!(v["memoryWaits"].as_array().unwrap().len(), 1);
        assert_eq!(v["watching"].as_array().unwrap().len(), 1);
        assert_eq!(v["wakes"].as_array().unwrap().len(), 2);
        assert_eq!(v["settings"]["stallWakeMinutes"], 10);
    }

    #[test]
    fn a_project_or_a_chat_narrows_every_list() {
        let (c, w, s, k) = rows();
        let v: Value = serde_json::from_str(&answer(c, w, s, k, json!({}), &json!({"project": "ppm"}))).unwrap();
        assert_eq!(v["chats"].as_array().unwrap().len(), 1);
        assert_eq!(v["wakes"].as_array().unwrap().len(), 1, "only wakes of the project's chats: {v}");
        let (c, w, s, k) = rows();
        let v: Value = serde_json::from_str(&answer(c, w, s, k, json!({}), &json!({"session_id": "bbbb"}))).unwrap();
        assert_eq!(v["chats"][0]["sessionId"], "bbbb-2");
        assert!(v["memoryWaits"].as_array().unwrap().is_empty());
        assert_eq!(v["wakes"][0]["kind"], "memory");
    }

    #[test]
    fn a_long_wake_list_keeps_the_newest_under_32_kb() {
        let wakes: Vec<Value> = (0..400).map(|i| json!({"at": i, "sessionId": "s", "kind": "background", "reason": "x".repeat(200), "outcome": "delivered"})).collect();
        let text = answer(vec![], vec![], vec![], wakes, json!({}), &json!({}));
        assert!(text.len() <= super::super::system_tools::SYSTEM_TOOL_MAX_BYTES);
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["wakes"].as_array().unwrap().last().unwrap()["at"], 399, "the newest are kept");
        assert!(v["omitted"].is_string());
    }
}
