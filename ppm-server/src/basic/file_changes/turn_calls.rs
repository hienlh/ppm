use serde_json::{json, Value};

fn visit(events: &Value, calls: &mut Vec<String>, paths: &mut Vec<String>) {
    for event in events
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["type"] == "tool_use")
    {
        let ids = event["toolUseId"].as_str().into_iter().chain(
            event["stepIds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|id| !id.starts_with("idx:")),
        );
        for id in ids {
            if !id.is_empty() && !calls.iter().any(|c| c == id) {
                calls.push(id.into());
            }
        }
        visit(&event["children"], calls, paths);
        let input = &event["input"];
        let tool = event["tool"].as_str().unwrap_or("");
        if !matches!(tool, "Write" | "Edit" | "MultiEdit" | "NotebookEdit") {
            continue;
        }
        if tool == "MultiEdit"
            && !input["edits"]
                .as_array()
                .is_some_and(|a| a.iter().any(Value::is_object))
        {
            continue;
        }
        let mut named: Vec<&str> = Vec::new();
        if matches!(tool, "Write" | "Edit") {
            named.extend(
                input["files"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|f| f["file_path"].as_str())
                    .filter(|p| !p.is_empty()),
            );
        }
        if named.is_empty() {
            named.extend(
                (tool == "NotebookEdit")
                    .then(|| input["notebook_path"].as_str())
                    .flatten()
                    .filter(|s| !s.is_empty())
                    .or(input["file_path"].as_str()),
            );
        }
        for path in named {
            if !path.is_empty() && !paths.iter().any(|p| p == path) {
                paths.push(path.into());
            }
        }
    }
}

pub(super) fn summarize(messages: &[Value], limit: usize) -> Value {
    let mut paths = Vec::new();
    let mut turns: Vec<Value> = Vec::new();
    let mut last_id = None;
    for m in messages {
        if m["role"] == "user"
            && !["compaction", "synthetic", "notPrompt"]
                .iter()
                .any(|k| m[k] == true)
        {
            if let Some(prompt) = m["content"]
                .as_str()
                .and_then(crate::basic::turns::prompt_text_of)
            {
                let id = m["turnId"].as_str();
                if id.is_none() || last_id != id {
                    let n = m["turnN"].as_u64().unwrap_or_else(|| {
                        turns.last().and_then(|t| t["n"].as_u64()).unwrap_or(0) + 1
                    });
                    let units: Vec<u16> = prompt.encode_utf16().take(201).collect();
                    let prompt = if units.len() > 200 {
                        format!("{}…", String::from_utf16_lossy(&units[..200]))
                    } else {
                        prompt
                    };
                    turns.push(json!({"n":n,"at":m["timestamp"],"prompt":prompt,"calls":[]}));
                    last_id = id;
                }
            }
        }
        let mut calls = Vec::new();
        visit(&m["events"], &mut calls, &mut paths);
        if m["role"] == "assistant" {
            if let Some(last) = turns.last_mut() {
                last["calls"]
                    .as_array_mut()
                    .unwrap()
                    .extend(calls.into_iter().map(Value::String));
            }
        }
    }
    let total = turns.len();
    // Key order is the reference's (`turns`, `total`, `paths`): `ppm chat turns --json` prints it as is.
    json!({"turns":&turns[total.saturating_sub(limit)..],"total":total,"paths":paths})
}
