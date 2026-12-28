//! `heavy_queue` (ppm/467): the machine's heavy-job queue for the PPM Assistant. Read-only and asks nothing (direct);
//! it is not listed as free of outside text, because commands come from chats. Changing who may run is not here: the
//! switch is `ai.heavy_queue_enabled`, the limit `ai.heavy_max_parallel` and the floor `ai.memory_block_free_gb`, all
//! through `settings_set` and its tiers (switching the queue off, raising the limit or lowering the floor asks on a card).
//!
//! It answers: whether the queue is on, free memory and the floor, the limit (0 = none), `running` (each lease: chat,
//! project, provider, kind, the memory held for it, since when, seconds left in its start-up), `waiting` (in order,
//! how long each has waited) and `outsideProcesses` (heavy processes running that no lease accounts for).
use super::system_tools::{bounded_json_32k, DropFrom};
use crate::Server;
use serde_json::Value;

/// The answer, from the gate's snapshot; filtered by the optional `project` and `session_id` (or its first characters).
pub(crate) fn answer(mut snapshot: Value, args: &Value) -> String {
    let session = args["session_id"].as_str().map(str::trim).filter(|s| !s.is_empty());
    let project = args["project"].as_str().map(str::trim).filter(|s| !s.is_empty());
    for key in ["running", "waiting"] {
        if let Some(rows) = snapshot[key].as_array_mut() {
            rows.retain(|r| {
                session.is_none_or(|s| r["sessionId"].as_str().unwrap_or("").starts_with(s))
                    && project.is_none_or(|p| r["project"].as_str() == Some(p))
            });
        }
    }
    let outside: Vec<Value> = snapshot["outsideProcesses"].as_array().cloned().unwrap_or_default();
    bounded_json_32k(snapshot, Some(("outsideProcesses", &outside, DropFrom::End)))
}

pub(crate) async fn call(s: &Server, args: &Value) -> Result<String, String> {
    let settings = crate::memory_guard::heavy_queue::QueueSettings::read(s).await.map_err(|e| e.1)?;
    let (free_mb, procs) = tokio::task::spawn_blocking(|| {
        (crate::metrics::read_system_commit().map(|c| c.free_mb), crate::memory_guard::heavy_queue::heavy_processes())
    })
    .await
    .map_err(|e| e.to_string())?;
    // Process command lines can carry what a chat typed: scrubbed whole, then shortened.
    let procs = crate::memory_guard::heavy_queue::scrub_procs(s, procs);
    let snapshot = s.memory_heavy_gate.snapshot(&procs, free_mb, &settings);
    Ok(answer(snapshot, args))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn snapshot() -> Value {
        json!({
            "freeGb": 14.2, "floorGb": 10.0, "maxParallel": 1,
            "running": [
                {"sessionId": "aaaa-1", "project": "pex", "kind": "test runner", "estimateGb": 4.0, "command": "npx vitest run"},
                {"sessionId": "bbbb-2", "project": "nxsys", "kind": "type check", "estimateGb": 3.0, "command": "git commit -m x"},
            ],
            "waiting": [{"position": 1, "sessionId": "cccc-3", "project": "pex", "kind": "type check", "estimateGb": 3.0}],
            "outsideProcesses": [{"pid": 77, "kind": "python model", "commandLine": "python -m whisper a.mp3"}],
        })
    }

    #[test]
    fn lists_the_queue_and_narrows_it_to_a_chat_or_project() {
        let all: Value = serde_json::from_str(&answer(snapshot(), &json!({}))).unwrap();
        assert_eq!(all["running"].as_array().unwrap().len(), 2);
        assert_eq!(all["waiting"][0]["sessionId"], "cccc-3");
        assert_eq!(all["outsideProcesses"][0]["pid"], 77);
        assert_eq!(all["maxParallel"], 1);

        let pex: Value = serde_json::from_str(&answer(snapshot(), &json!({"project": "pex"}))).unwrap();
        assert_eq!(pex["running"].as_array().unwrap().len(), 1);
        assert_eq!(pex["waiting"].as_array().unwrap().len(), 1);
        assert_eq!(pex["outsideProcesses"].as_array().unwrap().len(), 1, "outside processes belong to no chat");

        let one: Value = serde_json::from_str(&answer(snapshot(), &json!({"session_id": "bbbb"}))).unwrap();
        assert_eq!(one["running"][0]["project"], "nxsys");
        assert!(one["waiting"].as_array().unwrap().is_empty());
    }

    #[test]
    fn a_long_answer_stays_under_32_kib() {
        let mut big = snapshot();
        big["outsideProcesses"] =
            json!((0..2000).map(|i| json!({"pid": i, "kind": "type check", "commandLine": "x".repeat(150)})).collect::<Vec<_>>());
        let text = answer(big, &json!({}));
        assert!(text.len() <= 32 * 1024);
        assert!(text.contains("omitted"));
    }

    /// The live gate's snapshot carries the fields the tool's description names.
    #[test]
    fn the_gate_snapshot_has_the_fields_described() {
        let gate = crate::memory_guard::heavy_queue::HeavyCommandGate::default();
        let settings = crate::memory_guard::heavy_queue::QueueSettings { enabled: false, block_gb: 10.0, max_parallel: 0 };
        let v = gate.snapshot(&[], Some(14 * 1024), &settings);
        assert_eq!((&v["enabled"], &v["maxParallel"]), (&json!(false), &json!(0)));
        for key in ["enabled", "freeGb", "floorGb", "maxParallel", "running", "waiting", "outsideProcesses"] {
            assert!(v.get(key).is_some(), "{key}");
        }
        assert_eq!(v["freeGb"], 14.0);
    }
}
