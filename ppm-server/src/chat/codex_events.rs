use serde_json::{json, Value};
pub fn item_event(method: &str, item: &Value) -> Option<Value> {
    let started = method == "item/started";
    let id = &item["id"];
    let kind = item["type"].as_str()?;
    if matches!(kind, "agentMessage" | "userMessage" | "reasoning" | "plan") {
        return None;
    }
    if kind == "subAgentActivity" {
        let thread = item["agentThreadId"]
            .as_str()
            .or(item["agent_thread_id"].as_str())?;
        let path = item["agentPath"]
            .as_str()
            .or(item["agent_path"].as_str())
            .unwrap_or("subagent");
        let key = format!("subagent-{thread}");
        return Some(
            if !started && matches!(item["kind"].as_str(), Some("completed" | "failed")) {
                json!({"type":"tool_result","toolUseId":key,"output":format!("{path} finished")})
            } else {
                json!({"type":"tool_use","toolUseId":key,"tool":"Agent","input":{"description":path}})
            },
        );
    }
    if kind == "contextCompaction" {
        return Some(
            json!({"type":"system","subtype":if started{"compacting"}else{"compact_done"}}),
        );
    }
    let status = item["status"]
        .as_str()
        .or(item["status"]["type"].as_str())
        .unwrap_or("");
    let error = matches!(status, "declined" | "failed")
        || item["exitCode"].as_i64().is_some_and(|c| c != 0);
    let (tool, input, output) = match kind {
        "commandExecution" => {
            let raw = item["command"].as_str().unwrap_or("");
            let shell = if raw.to_lowercase().contains("powershell")
                || raw.to_lowercase().contains("pwsh")
            {
                "PowerShell"
            } else {
                "Bash"
            };
            let cmd = item["commandActions"]
                .as_array()
                .and_then(|a| a.first())
                .and_then(|a| a["command"].as_str())
                .unwrap_or(raw);
            let mut input = json!({"command":cmd});
            if item["cwd"].is_string() {
                input["cwd"] = item["cwd"].clone();
            }
            let output = item["aggregatedOutput"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(if status == "declined" {
                    "Declined by the user. The command did not run."
                } else {
                    ""
                });
            (shell, input, output.to_owned())
        }
        "imageView" => (
            "Read",
            json!({"file_path":item["path"]}),
            item["path"].as_str().unwrap_or("").to_owned(),
        ),
        "mcpToolCall" => (
            "MCP",
            json!({"server":item["server"],"tool":item["tool"],"arguments":item["arguments"]}),
            item["result"].to_string(),
        ),
        "fileChange" => (
            "Edit",
            json!({"changes":item["changes"]}),
            if error { "failed" } else { "applied" }.to_owned(),
        ),
        _ => return None,
    };
    if started {
        return Some(json!({"type":"tool_use","tool":tool,"input":input,"toolUseId":id}));
    }
    let mut result = json!({"type":"tool_result","output":crate::git::message::redact(&output).chars().take(8192).collect::<String>(),"isError":error,"toolUseId":id});
    if item["exitCode"].is_number() {
        result["exitCode"] = item["exitCode"].clone();
    }
    Some(result)
}
