//! ppm/300: what a restart cuts or stops in a Claude chat whose phase reads `idle`, through the chat actor and a scripted
//! CLI. Background work still running when the server ends is read back from the session trace for the restart news
//! (`assistant::restart_scan`), and the status route says when the CLI is in a turn it opened by itself, which a deploy
//! has to count as cut.

use super::notify_done_tests::{dones, message, rig_with, settle, Rig};
use super::*;
use crate::assistant::restart_scan;

/// `@@left@@` ends its turn with a background command running. `@@ended@@` does the same, and the command ends before the
/// next message. `@@own@@` ends its turn, then the CLI opens one for the ended command and stands in a tool call until
/// the file `go` is there.
const FAKE_CLI: &str = r#"#!/usr/bin/env python3
import json, os, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

n = 0
for line in sys.stdin:
    msg = json.loads(line)
    if msg.get("type") == "control_request":
        send({"type": "control_response", "response": {"subtype": "success", "request_id": msg["request_id"], "response": {}}})
        continue
    if msg.get("type") != "user":
        continue
    sid, text = msg["session_id"], json.dumps(msg)
    def assistant(block):
        global n
        n += 1
        send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "a-%d" % n,
              "message": {"role": "assistant", "content": [block]}})
    def result():
        send({"type": "result", "subtype": "success", "session_id": sid, "is_error": False, "result": "ok"})
    def task(subtype, **more):
        send(dict({"type": "system", "subtype": subtype, "task_id": "bg1", "tool_use_id": "toolu_bg", "session_id": sid}, **more))
    assistant({"type": "tool_use", "id": "toolu_bg", "name": "Bash",
               "input": {"command": "make all", "description": "Build everything", "run_in_background": True}})
    task("task_started")
    assistant({"type": "text", "text": "started the build"})
    result()
    if "@@left@@" in text:
        continue
    time.sleep(0.2)
    task("task_updated", patch={"status": "completed"})
    task("task_notification", status="completed", output_file="", summary="done")
    send({"type": "system", "subtype": "init", "session_id": sid, "mcp_servers": []})
    if "@@own@@" in text:
        assistant({"type": "tool_use", "id": "toolu_long", "name": "Bash", "input": {"command": "make test"}})
        while not os.path.exists(os.path.join(HERE, "go")):
            time.sleep(0.02)
    assistant({"type": "text", "text": "the build passed"})
    result()
"#;

async fn rig(token: &str) -> Rig {
    let rig = rig_with(FAKE_CLI, message(token, true), |_| {}).await;
    crate::storage::open_known(&rig.server.home, Some(rig.server.db_id))
        .unwrap()
        .execute("INSERT OR IGNORE INTO chat_sessions(id,project,title,created) VALUES(?1,'demo','Builds','2026-12-24T00:00:00.000Z')", [&rig.sid])
        .unwrap();
    rig
}

/// The two lists of the restart news for a server that ended now: cut off mid-turn, background work stopped.
fn restart_now(rig: &Rig) -> (Vec<Value>, Vec<Value>) {
    crate::session_trace::flush_sync();
    let db = crate::storage::open_known(&rig.server.home, Some(rig.server.db_id)).unwrap();
    let trace = crate::session_trace::open(&rig.server.home).unwrap();
    let deps = restart_scan::LiveDeps::new(&db, Box::new(|_| None), None);
    let at = jiff::Timestamp::now().as_millisecond() + 1;
    let (cut_off, background) = restart_scan::scan(&trace, &deps, 0, at, Some(at)).unwrap();
    (cut_off.chats, background.chats)
}

async fn status_row(rig: &Rig) -> Value {
    use tower::ServiceExt;
    crate::session_trace::flush_sync();
    let request = axum::http::Request::get("/api/chat/sessions/status?sinceHours=1").body(axum::body::Body::empty()).unwrap();
    let response = crate::basic::chat_status::routes().with_state(rig.server.clone()).oneshot(request).await.unwrap();
    let body: Value = serde_json::from_slice(&axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    body["data"]["sessions"].as_array().unwrap().iter().find(|s| s["sessionId"] == rig.sid.as_str()).cloned().unwrap_or_else(|| panic!("listed: {body}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_background_command_still_running_at_the_restart_is_in_the_news() {
    let mut rig = rig("@@left@@").await;
    dones(&mut rig, 1).await;
    settle(200).await;
    let (cut_off, background) = restart_now(&rig);
    assert!(cut_off.is_empty(), "its turn had ended: {cut_off:?}");
    assert_eq!(background.len(), 1, "{background:?}");
    assert_eq!(background[0]["sessionId"], rig.sid.as_str());
    let task = &background[0]["tasks"][0];
    assert_eq!((&task["taskId"], &task["tool"], &task["description"]), (&json!("bg1"), &json!("Bash"), &json!("Build everything")));
    let row = status_row(&rig).await;
    assert_eq!((&row["phase"], &row["backgroundTasks"]), (&json!("idle"), &json!(1)), "{row}");
    assert!(row.get("ownTurn").is_none(), "{row}");
    rig.task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_background_command_that_ended_is_not_in_the_news() {
    let mut rig = rig("@@ended@@").await;
    dones(&mut rig, 2).await;
    settle(200).await;
    let (cut_off, background) = restart_now(&rig);
    assert!(cut_off.is_empty() && background.is_empty(), "{cut_off:?} {background:?}");
    let row = status_row(&rig).await;
    assert!(row.get("ownTurn").is_none() && row.get("backgroundTasks").is_none(), "{row}");
    assert_eq!(row["lastTurn"]["outcome"], "done", "{row}");
    rig.task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_the_cli_opened_by_itself_is_told_as_running_and_cut() {
    let mut rig = rig("@@own@@").await;
    dones(&mut rig, 1).await;
    settle(1000).await;
    let row = status_row(&rig).await;
    // The chat shows the CLI's own turn working from its first block (`queued_turn_started`), and the row still marks it
    // as a turn the CLI opened by itself, which a deploy has to count as cut.
    assert_eq!(row["phase"], "thinking", "{row}");
    assert_eq!((&row["ownTurn"], &row["lastTurn"]["outcome"]), (&json!(true), &json!("running")), "{row}");
    let (cut_off, background) = restart_now(&rig);
    assert_eq!(cut_off.len(), 1, "{cut_off:?}");
    assert!(background.is_empty(), "{background:?}");
    std::fs::write(rig._tmp.path().join("cli/go"), "").unwrap();
    dones(&mut rig, 1).await;
    settle(300).await;
    let row = status_row(&rig).await;
    assert!(row.get("ownTurn").is_none(), "{row}");
    assert_eq!(row["lastTurn"]["outcome"], "done", "{row}");
    rig.task.abort();
}
