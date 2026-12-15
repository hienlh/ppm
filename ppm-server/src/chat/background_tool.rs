//! "Run in background" on a shell command still running in a Claude chat (ppm/152, the look of Claude's desktop
//! app): the tab sends `{type: "background_tool", toolUseId}` and the live CLI moves that one call to the background
//! (the SDK's `Query.backgroundTasks(toolUseId)`, control request `background_tasks` with a `tool_use_id`). The CLI then
//! answers the tool call itself and reports the shell like any other background shell. ppm-rs only: TS PPM has no such
//! message (`docs/ts-sync.md`).
//!
//! Only the asking tab hears the answer, `{type: "background_tool_result", sessionId, toolUseId, backgrounded}` plus
//! `error` on a refusal, so it can say so; the rest of the change reaches every device through the CLI's own frames.

use serde_json::{json, Value};
use std::time::Duration;

/// How long the tab waits for the CLI: the move is quick, and a CLI that never answers must not hold the socket.
const ANSWER_WITHIN: Duration = Duration::from_secs(10);

/// The tool call a `background_tool` frame names: a non-empty string, or nothing to do.
pub(crate) fn tool_use_id(frame: &Value) -> Option<String> {
    frame["toolUseId"].as_str().filter(|id| !id.is_empty()).map(str::to_owned)
}

/// The control request that moves one call to the background.
pub(crate) fn request(tool_use_id: &str) -> Value {
    json!({"subtype": "background_tasks", "tool_use_id": tool_use_id})
}

/// The frame the asking tab gets. The SDK reads the CLI's `backgrounded` as true when it is absent (`?? true`).
pub(crate) fn answer(session: &str, tool_use_id: &str, result: Result<Value, String>) -> Value {
    match result {
        Ok(response) => json!({
            "type": "background_tool_result",
            "sessionId": session,
            "toolUseId": tool_use_id,
            "backgrounded": response["backgrounded"].as_bool().unwrap_or(true),
        }),
        Err(error) => json!({
            "type": "background_tool_result",
            "sessionId": session,
            "toolUseId": tool_use_id,
            "backgrounded": false,
            "error": error,
        }),
    }
}

/// Asks the chat's live CLI; with none (the turn ended, or another provider) the answer is a refusal.
pub(crate) async fn run(controller: Option<crate::claude::Controller>, session: &str, tool_use_id: &str) -> Value {
    let Some(controller) = controller else {
        return answer(session, tool_use_id, Err("No live Claude CLI to move the command".to_owned()));
    };
    let result = match tokio::time::timeout(ANSWER_WITHIN, controller.request(request(tool_use_id), true)).await {
        Ok(Ok(response)) => Ok(response),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("Claude did not answer".to_owned()),
    };
    answer(session, tool_use_id, result)
}

/// Asks off the tab's socket loop and hands the answer to that tab's own channel. A CLI is read only while a turn
/// runs, so one whose turn just ended answers nothing until the timeout; awaited inline, that froze the tab's
/// socket (its Stop included) for up to ten seconds.
pub(crate) fn spawn(
    controller: Option<crate::claude::Controller>,
    session: String,
    tool_use_id: String,
    tab: tokio::sync::mpsc::Sender<String>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let reply = run(controller, &session, &tool_use_id).await;
        log_info!("chat", "session={session} background_tool toolUseId={tool_use_id} backgrounded={}", reply["backgrounded"]);
        let _ = tab.send(reply.to_string()).await;
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_tool_use_id_and_builds_the_request() {
        assert_eq!(tool_use_id(&json!({"type": "background_tool", "toolUseId": "toolu_1"})).as_deref(), Some("toolu_1"));
        assert_eq!(tool_use_id(&json!({"type": "background_tool", "toolUseId": ""})), None);
        assert_eq!(tool_use_id(&json!({"type": "background_tool", "toolUseId": 7})), None);
        assert_eq!(request("toolu_1"), json!({"subtype": "background_tasks", "tool_use_id": "toolu_1"}));
    }

    #[test]
    fn an_answer_with_no_flag_counts_as_moved_and_an_error_as_refused() {
        assert_eq!(answer("s", "t", Ok(json!({})))["backgrounded"], true);
        assert_eq!(answer("s", "t", Ok(json!({"backgrounded": false})))["backgrounded"], false);
        assert_eq!(
            answer("s", "t", Err("nope".into())),
            json!({"type": "background_tool_result", "sessionId": "s", "toolUseId": "t", "backgrounded": false, "error": "nope"})
        );
    }

    #[tokio::test]
    async fn with_no_live_cli_the_tab_is_told_no() {
        let reply = run(None, "s", "t").await;
        assert_eq!(reply["backgrounded"], false);
        assert_eq!(reply["error"], "No live Claude CLI to move the command");
    }

    /// A fake CLI that moves only `toolu_run` and refuses the rest: the request reaches the CLI with the call's id, and
    /// the CLI's answer reaches the tab.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_live_cli_is_asked_for_that_one_call() {
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("cli.py");
        crate::test_fake_script::write_fake_script(&cli, r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    f = json.loads(line)
    r = f.get("request", {})
    if f.get("type") == "control_request" and r.get("subtype") == "background_tasks":
        if r.get("tool_use_id") == "toolu_run":
            print(json.dumps({"type": "control_response", "response": {"subtype": "success", "request_id": f["request_id"], "response": {"backgrounded": True}}}), flush=True)
        else:
            print(json.dumps({"type": "control_response", "response": {"subtype": "error", "request_id": f["request_id"], "error": "no such running tool"}}), flush=True)
    elif f.get("type") == "control_request":
        print(json.dumps({"type": "control_response", "response": {"subtype": "success", "request_id": f["request_id"], "response": {}}}), flush=True)
"#);
        let mut conn = crate::claude::Connection::spawn(&cli, dir.path(), &crate::accounts::CliLogin::default(), &[]).unwrap();
        conn.initialize().await.unwrap();
        for (id, moved, error) in [("toolu_run", true, None), ("toolu_gone", false, Some("no such running tool"))] {
            let asking = tokio::spawn({
                let control = conn.controller();
                async move { run(Some(control), "s1", id).await }
            });
            // Answers reach their waiter only while the turn loop reads the CLI.
            let mut reading = Box::pin(conn.receive());
            let reply = tokio::select! {
                r = asking => r.unwrap(),
                f = &mut reading => panic!("the answer leaked into the turn loop: {f:?}"),
            };
            drop(reading);
            assert_eq!(reply["toolUseId"], id);
            assert_eq!(reply["backgrounded"], moved);
            assert_eq!(reply["error"].as_str(), error);
        }

        // Between turns nobody reads the CLI. The socket hands the ask off and goes on at once; the answer reaches
        // the tab's own channel when the CLI is read again.
        let (tab, mut tab_rx) = tokio::sync::mpsc::channel(4);
        let started = std::time::Instant::now();
        let asking = spawn(Some(conn.controller()), "s1".into(), "toolu_run".into(), tab);
        assert!(started.elapsed() < Duration::from_millis(50), "spawn waited for the CLI");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(tab_rx.try_recv().is_err(), "answered before the CLI was read");
        let mut reading = Box::pin(conn.receive());
        let frame = tokio::select! {
            f = tab_rx.recv() => f.unwrap(),
            f = &mut reading => panic!("the answer leaked into the turn loop: {f:?}"),
        };
        drop(reading);
        asking.await.unwrap();
        let reply: Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(reply["type"], "background_tool_result");
        assert_eq!(reply["toolUseId"], "toolu_run");
        assert_eq!(reply["backgrounded"], true);
    }
}
