use serde_json::{json, Value};

/// The text of a Codex `error` notification as the reference's mapper shows it: `error.message`, else the notification's
/// own `message`, else "codex error", through `redactTruncate` (256 for a retry notice, 1024 for an error).
pub fn error_text(params: &Value, max: usize) -> String {
    let raw = params["error"]["message"].as_str().or(params["message"].as_str()).unwrap_or("codex error");
    super::codex_redact::redact_truncate(&Value::String(raw.to_owned()), max)
}
/// TS `mapCodexEvent`'s reasoning cases: each delta as a `thinking` event, verbatim, and a blank line where a new
/// summary section starts.
pub fn reasoning_event(method: &str, params: &Value) -> Option<Value> {
    match method {
        "item/reasoning/textDelta" | "item/reasoning/summaryTextDelta" => {
            params["delta"].as_str().map(|d| json!({"type": "thinking", "content": d}))
        }
        "item/reasoning/summaryPartAdded" => Some(json!({"type": "thinking", "content": "\n\n"})),
        _ => None,
    }
}
pub fn item_event(method: &str, item: &Value) -> Option<Value> {
    let started = method == "item/started";
    let id = &item["id"];
    let kind = item["type"].as_str()?;
    // `request_user_input_async`: Codex answers the tool `{"accepted":true}` and completes an agent message carrying the
    // questions. Dropping it here left the model sure it had asked while the user saw nothing.
    if !started && matches!(kind, "agentMessage" | "AgentMessage") {
        if let Some(question) = super::codex_history::async_question(item) {
            return Some(question);
        }
    }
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
                let mut event = json!({"type":"tool_use","toolUseId":key,"tool":"Agent","input":{"description":path}});
                if item["kind"] == "interrupted" {
                    event["interrupted"] = json!(true);
                }
                event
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
    let mut mcp = None;
    let mut mcp_failed = false;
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
            // `commandDisplayText`: every unwrapped action JavaScript's trim() finds non-blank, one
            // per line; none leaves the wrapped command, which beats an empty card.
            let actions: Vec<&str> = item["commandActions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| a["command"].as_str())
                .filter(|c| !crate::basic::appearance::js_trim(c).is_empty())
                .collect();
            let cmd = if actions.is_empty() { raw.to_owned() } else { actions.join("\n") };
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
        "mcpToolCall" => {
            let (answer, failed) = mcp_outcome(item);
            mcp_failed = failed;
            (
                mcp.insert(mcp_tool_name(item)).as_str(),
                json!({"server":item["server"],"tool":item["tool"],"arguments":item["arguments"]}),
                match answer {
                    Value::String(text) => text,
                    other => other.to_string(),
                },
            )
        }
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
    let mut result = json!({"type":"tool_result","output":crate::git::message::redact(&output).chars().take(8192).collect::<String>(),"isError":error||mcp_failed,"toolUseId":id});
    if item["exitCode"].is_number() {
        result["exitCode"] = item["exitCode"].clone();
    }
    Some(result)
}

/// The name of an MCP call's card, `<server>:<tool>` as TS sends it: the web reads PPM's own tools by it, live and
/// in a reopened chat.
pub(crate) fn mcp_tool_name(item: &Value) -> String {
    format!(
        "{}:{}",
        item["server"].as_str().unwrap_or("mcp"),
        item["tool"].as_str().unwrap_or("tool")
    )
}

/// What an MCP call answered and whether it carries an error, as TS (`mcpResultText(item.result) ?? item.error`):
/// the web's cards read this text, never the `{"content":[…]}` wrapper around it.
pub(crate) fn mcp_outcome(item: &Value) -> (Value, bool) {
    let error = &item["error"];
    let answer = match &item["result"] {
        Value::Null if error.is_null() => Value::String(String::new()),
        Value::Null => error.clone(),
        result => Value::String(mcp_result_text(result)),
    };
    (answer, !error.is_null())
}

/// The text blocks of a result, an image as a label so its base64 stays out of the card.
fn mcp_result_text(result: &Value) -> String {
    let Some(content) = result["content"].as_array() else {
        return result.as_str().map_or_else(|| result.to_string(), str::to_owned);
    };
    content
        .iter()
        .map(|block| match (block["type"].as_str(), block["text"].as_str()) {
            (Some("text"), Some(text)) => text.to_owned(),
            (Some("image"), _) => match block["mimeType"].as_str() {
                Some(mime) if !mime.is_empty() => format!("[image {mime}]"),
                _ => "[image]".to_owned(),
            },
            _ => block.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    /// `tests/web/codex-mcp-result.test.ts` feeds these outputs to the web's card readers.
    #[test]
    fn an_mcp_result_reaches_the_card_as_its_text() {
        let done = |extra: serde_json::Value| {
            let mut item = json!({"type":"mcpToolCall","id":"m","server":"ppm_sessions","tool":"create_session","status":"completed"});
            item.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            super::item_event("item/completed", &item).unwrap()
        };
        let answer = r#"{"sessionId":"s-1","title":"Docs"}"#;
        let ev = done(json!({"result":{"content":[{"type":"text","text":answer}]}}));
        assert_eq!((&ev["output"], &ev["isError"]), (&json!(answer), &json!(false)));
        let ev = done(json!({"result":{"content":[{"type":"text","text":"2 problems"},{"type":"image","mimeType":"image/png","data":"iVBORw0KGgo"}]}}));
        assert_eq!(ev["output"], "2 problems\n[image image/png]");
        let ev = done(json!({"status":"failed","result":null,"error":{"message":"No memory m-9"}}));
        assert_eq!((&ev["output"], &ev["isError"]), (&json!(r#"{"message":"No memory m-9"}"#), &json!(true)));
        let ev = done(json!({"error":"timed out"}));
        assert_eq!((&ev["output"], &ev["isError"]), (&json!("timed out"), &json!(true)));
        assert_eq!(done(json!({}))["output"], "");
    }

    #[test]
    fn an_mcp_call_is_named_by_server_and_tool() {
        let item = json!({"type":"mcpToolCall","id":"m","server":"ppm_tabs","tool":"memory_read","arguments":{"id":"m-1"}});
        let ev = super::item_event("item/started", &item).unwrap();
        assert_eq!(ev["tool"], "ppm_tabs:memory_read");
        assert_eq!(ev["input"], json!({"server":"ppm_tabs","tool":"memory_read","arguments":{"id":"m-1"}}));
        assert_eq!(super::item_event("item/started", &json!({"type":"mcpToolCall","id":"m"})).unwrap()["tool"], "mcp:tool");
    }

    #[test]
    fn a_completed_agent_message_with_questions_is_shown_live_as_an_inline_question() {
        // Codex 0.177.4's `request_user_input_async`: questions named `title`, the message delivered `async`.
        let item = json!({"type":"agentMessage","id":"call_1","phase":"final_answer","delivery":"async","content":[],
            "questions":[{"title":"Which auth?","options":[{"label":"IAM"},{"label":"Password"}]}]});
        let ev = super::item_event("item/completed", &item).expect("an inline question card");
        assert_eq!(ev["type"], "tool_use");
        assert_eq!(ev["tool"], "RequestUserInput");
        assert_eq!(ev["toolUseId"], "call_1");
        assert_eq!(ev["input"]["questions"][0]["question"], "Which auth?");
        assert_eq!(ev["input"]["questions"][0]["options"], json!([{"label":"IAM"},{"label":"Password"}]));
        // Only once, when completed; an ordinary agent message is still streamed as text, not a card.
        assert!(super::item_event("item/started", &item).is_none());
        assert!(super::item_event("item/completed", &json!({"type":"agentMessage","id":"m","text":"hi"})).is_none());
        assert!(super::item_event("item/completed", &json!({"type":"agentMessage","id":"m","questions":[]})).is_none());
    }

    #[test]
    fn an_error_s_text_is_picked_and_redacted_as_the_reference_maps_it() {
        let key = "sk-fixtureFAKEtoken0123456789";
        assert_eq!(super::error_text(&json!({"error":{"message":format!("bad key {key}")}}), 1024), "bad key sk-***");
        assert_eq!(super::error_text(&json!({"error":{"code":1},"message":"top level"}), 1024), "top level");
        assert_eq!(super::error_text(&json!({"error":null}), 1024), "codex error");
        let long = super::error_text(&json!({"error":{"message":format!("{key} {}", "x".repeat(300))}}), 256);
        assert!(long.starts_with("sk-*** xxx") && long.ends_with("… [truncated 51 chars]"), "{long}");
    }

    use super::*;

    #[test]
    fn only_an_interrupted_agent_is_marked_so() {
        let card = |kind: &str| item_event("item/completed", &json!({"type":"subAgentActivity","agentThreadId":"t","agentPath":"/root/a","kind":kind})).unwrap();
        assert_eq!(card("interrupted")["interrupted"], json!(true));
        assert_eq!(card("started").get("interrupted"), None);
        assert_eq!(card("completed")["type"], "tool_result");
    }

    fn shown(item: Value) -> Value {
        item_event("item/started", &item).unwrap()["input"]["command"].clone()
    }

    #[test]
    fn a_command_card_shows_every_non_blank_action_one_per_line() {
        let raw = "/bin/bash -lc 'git status && git diff'";
        let item = |actions: Value| json!({"type":"commandExecution","id":"c","command":raw,"commandActions":actions});
        assert_eq!(
            shown(item(json!([{"type":"unknown","command":"git status"},{"type":"unknown","command":"  "},{"command":7},{"type":"unknown","command":"git diff"}]))),
            "git status\ngit diff"
        );
        // Blank to JavaScript's trim() (a BOM) falls back to the wrapped command; U+0085 is not blank to it.
        assert_eq!(shown(item(json!([{"type":"unknown","command":"\u{FEFF}"}]))), raw);
        assert_eq!(shown(item(json!([{"type":"unknown","command":"\u{85}"}]))), "\u{85}");
        assert_eq!(shown(item(json!([]))), raw);
        assert_eq!(shown(item(json!({"command":"x"}))), raw);
        assert_eq!(shown(json!({"type":"commandExecution","id":"c","command":raw})), raw);
    }
}
