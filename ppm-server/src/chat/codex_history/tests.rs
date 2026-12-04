use super::*;
use std::io::Write;

fn lines(records: &[Value]) -> Vec<String> {
    records.iter().map(Value::to_string).collect()
}

fn run(records: &[Value], mode: Mode) -> Vec<Value> {
    let text = lines(records);
    let has_items = text.iter().any(|l| l.contains("\"item_completed\""));
    parse(&mut SliceLines(&text), has_items, mode, &mut no_subagents).unwrap().unwrap()
}

fn ev(ts: &str, payload: Value) -> Value {
    json!({"timestamp": ts, "type": "event_msg", "payload": payload})
}

fn item(ts: &str, item: Value) -> Value {
    ev(ts, json!({"type": "item_completed", "item": item}))
}

fn resp(ts: &str, payload: Value) -> Value {
    json!({"timestamp": ts, "type": "response_item", "payload": payload})
}

#[test]
fn response_items_become_tool_events_on_the_next_assistant_turn() {
    let out = run(
        &[
            json!({"type": "session_meta", "payload": {"id": "t", "cwd": "/w"}}),
            ev("t1", json!({"type": "task_started", "turn_id": "turn-a"})),
            ev("t1", json!({"type": "user_message", "message": "run it"})),
            resp("t2", json!({"type": "function_call", "name": "shell_command", "call_id": "c1", "arguments": "{\"command\":\"pwsh -c ls\",\"workdir\":\"/w\"}"})),
            resp("t3", json!({"type": "function_call_output", "call_id": "c1", "output": "Exit code: 2\nboom"})),
            resp("t3", json!({"type": "custom_tool_call", "name": "apply_patch", "call_id": "c2", "input": "*** Begin Patch\n*** Add File: a.txt\n+hi\n*** Update File: b.txt\n@@\n-old\n+new\n*** End Patch"})),
            resp("t3", json!({"type": "web_search_call", "call_id": "c3", "arguments": "{\"q\":1}"})),
            ev("t4", json!({"type": "agent_message", "message": "done"})),
        ],
        Mode::default(),
    );
    assert_eq!(out.len(), 2);
    assert_eq!(out[0], json!({"id": "rollout-0", "role": "user", "content": "run it", "timestamp": "t1", "turnId": "turn-a"}));
    let events = out[1]["events"].as_array().unwrap();
    assert_eq!(events[0], json!({"type": "tool_use", "tool": "PowerShell", "input": {"command": "pwsh -c ls", "cwd": "/w"}, "toolUseId": "c1"}));
    assert_eq!(events[1], json!({"type": "tool_result", "output": "Exit code: 2\nboom", "isError": true, "toolUseId": "c1"}));
    assert_eq!(events[2]["tool"], "Write");
    assert_eq!(events[2]["input"]["files"].as_array().unwrap().len(), 2);
    assert_eq!(events[2]["input"]["files"][1], json!({"file_path": "b.txt", "op": "update", "old_string": "old", "new_string": "new"}));
    assert_eq!(events[3], json!({"type": "tool_use", "tool": "web_search_call", "input": {"q": 1}, "toolUseId": "c3"}));
    assert_eq!(events[4], json!({"type": "text", "content": "done"}));
    assert_eq!(out[1]["turnId"], "turn-a");
    let keys: Vec<&str> = out[1].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, ["id", "role", "content", "events", "timestamp", "turnId"]);
}

#[test]
fn item_records_win_over_response_items_and_carry_outputs() {
    let out = run(
        &[
            ev("t1", json!({"type": "user_message", "message": "go"})),
            resp("t2", json!({"type": "function_call", "name": "x", "call_id": "ignored", "arguments": "{}"})),
            item("t2", json!({"type": "CommandExecution", "id": "i1", "command": ["bash", "-lc", "ls"], "parsed_cmd": [{"cmd": "ls"}], "cwd": "/w", "aggregated_output": "", "exit_code": 0, "status": "declined"})),
            item("t3", json!({"type": "FileChange", "id": "i2", "changes": {"/w/a": {"type": "delete", "content": "gone"}}, "status": "completed"})),
            item("t3", json!({"type": "AgentMessage", "id": "q1", "questions": [{"question": "Pick?", "options": ["a", {"label": "b", "description": "B"}, 3]}]})),
            item("t4", json!({"type": "AgentMessage", "content": [{"type": "text", "text": "ok"}]})),
        ],
        Mode::default(),
    );
    let events = out[1]["events"].as_array().unwrap();
    assert_eq!(events.len(), 6);
    assert_eq!(events[0], json!({"type": "tool_use", "tool": "Bash", "input": {"command": "ls", "cwd": "/w"}, "toolUseId": "i1"}));
    assert_eq!(events[1], json!({"type": "tool_result", "output": DECLINED_COMMAND_OUTPUT, "isError": true, "toolUseId": "i1"}));
    assert_eq!(events[2], json!({"type": "tool_use", "tool": "Edit", "input": {"file_path": "/w/a", "old_string": "gone", "new_string": ""}, "toolUseId": "i2"}));
    assert_eq!(events[3], json!({"type": "tool_result", "output": "delete /w/a", "isError": false, "toolUseId": "i2"}));
    assert_eq!(events[4], json!({"type": "tool_use", "tool": "RequestUserInput", "toolUseId": "q1", "input": {"questions": [{"id": "0", "question": "Pick?", "options": [{"label": "a"}, {"label": "b", "description": "B"}]}]}}));
}

#[test]
fn a_compaction_starts_over_from_its_replacement_history() {
    let records = [
        ev("t1", json!({"type": "user_message", "message": "first"})),
        ev("t2", json!({"type": "agent_message", "message": "one"})),
        json!({"timestamp": "t3", "type": "compacted", "payload": {"message": "S1", "replacement_history": [
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "first"}]},
            {"type": "message", "role": "developer", "content": "x"},
            {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": ""}]},
        ]}}),
        ev("t4", json!({"type": "user_message", "message": "second"})),
        ev("t5", json!({"type": "agent_message", "message": "two"})),
    ];
    let out = run(&records, Mode::default());
    assert_eq!(out[0], json!({"id": "rollout-2", "role": "user", "content": "first", "timestamp": "t3", "synthetic": true}));
    assert_eq!(out[1]["content"], "second");
    assert_eq!(out.len(), 3);
    let full = run(&records, Mode { full: true, pre_compact_index: None });
    assert_eq!(full[2], json!({"id": "codex-compacted-2", "role": "system", "content": COMPACTED_MARKER, "timestamp": "t3", "synthetic": true}));
    let before = run(&records, Mode { full: false, pre_compact_index: Some(1) });
    assert_eq!(before.iter().map(|m| m["content"].clone()).collect::<Vec<_>>(), [json!("first"), json!("one")]);
}

#[test]
fn a_rollback_drops_the_turns_it_names() {
    let out = run(
        &[
            ev("t1", json!({"type": "user_message", "message": "a"})),
            ev("t2", json!({"type": "agent_message", "message": "A"})),
            ev("t3", json!({"type": "user_message", "message": "b"})),
            ev("t4", json!({"type": "agent_message", "message": "B"})),
            ev("t5", json!({"type": "thread_rolled_back", "num_turns": 1})),
        ],
        Mode::default(),
    );
    assert_eq!(out.iter().map(|m| m["content"].clone()).collect::<Vec<_>>(), [json!("a"), json!("A")]);
}

#[test]
fn arguments_that_parse_to_null_answer_nothing_as_the_reference_throws() {
    let text = lines(&[ev("t1", json!({"type": "user_message", "message": "a"})), resp("t2", json!({"type": "function_call", "name": "x", "arguments": "null"}))]);
    assert!(parse(&mut SliceLines(&text), false, Mode::default(), &mut no_subagents).unwrap().is_none());
}

fn write_rollout(dir: &Path, name: &str, records: &[Value], tail: &str) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join(name);
    let mut f = File::create(&path).unwrap();
    for r in records {
        writeln!(f, "{r}").unwrap();
    }
    f.write_all(tail.as_bytes()).unwrap();
    path
}

fn protected_for(home: &Path) -> crate::protected::Protected {
    crate::protected::Protected::new(&home.join("data"), home).unwrap()
}

#[test]
fn a_folder_read_heads_the_view_with_the_compact_card_and_nests_subagents() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("sessions/2026/12/01");
    let thread = "11111111-1111-4111-8111-111111111111";
    let child = "22222222-2222-4222-8222-222222222222";
    write_rollout(
        &dir,
        &format!("rollout-2026-12-01T00-00-01-{child}.jsonl"),
        &[
            json!({"type": "session_meta", "payload": {"id": child, "cwd": "/w", "parent_thread_id": thread}}),
            item("c1", json!({"type": "CommandExecution", "id": "k", "command": "ls", "aggregated_output": "x", "exit_code": 0, "status": "completed"})),
            json!({"type": "event_msg", "payload": {"type": "task_complete", "error": "{\"error\":{\"message\":\"quota\"}}"}}),
        ],
        "",
    );
    let path = write_rollout(
        &dir,
        &format!("rollout-2026-12-01T00-00-00-{thread}.jsonl"),
        &[
            json!({"type": "session_meta", "payload": {"id": thread, "cwd": "/w"}}),
            ev("t1", json!({"type": "user_message", "message": "a"})),
            json!({"timestamp": "t2", "type": "compacted", "payload": {"message": "S1"}}),
            ev("t3", json!({"type": "user_message", "message": "b"})),
            item("t4", json!({"type": "SubAgentActivity", "agent_thread_id": child, "agent_path": "/root/x", "kind": "started"})),
            item("t5", json!({"type": "SubAgentActivity", "agent_thread_id": child, "agent_path": "/root/x", "kind": "completed"})),
        ],
        "{\"type\":\"compacted\",\"payload\":{\"message\":\"partial item_completed\"}}",
    );
    let protected = protected_for(tmp.path());
    let (out, found) = folder_messages(&tmp.path().join("sessions"), thread, Some("/w"), false, &protected);
    assert_eq!(found.as_deref(), Some(path.as_path()));
    assert_eq!(out[0]["id"], format!("codex-compact-{thread}#1"));
    assert_eq!(out[0]["content"], format!("S1\n\nread the full transcript at: {}", path.display()));
    assert_eq!(out[1]["content"], "b");
    let events = out[2]["events"].as_array().unwrap();
    assert_eq!(events[0]["tool"], "Agent");
    assert_eq!(events[0]["transcriptAvailable"], true);
    assert_eq!(events[0]["children"].as_array().unwrap().len(), 2);
    assert_eq!(events[1], json!({"type": "tool_result", "output": "quota", "toolUseId": format!("subagent-{child}")}));
    // Another project's folder answers nothing.
    assert!(folder_messages(&tmp.path().join("sessions"), thread, Some("/other"), false, &protected).0.is_empty());
}

#[test]
fn pre_compact_walks_back_one_boundary_at_a_time() {
    let tmp = tempfile::tempdir().unwrap();
    let thread = "33333333-3333-4333-8333-333333333333";
    let path = write_rollout(
        tmp.path(),
        &format!("rollout-x-{thread}.jsonl"),
        &[
            json!({"type": "session_meta", "payload": {"id": thread, "cwd": "/w"}}),
            ev("t1", json!({"type": "user_message", "message": "a"})),
            json!({"timestamp": "t2", "type": "compacted", "payload": {"message": "S1"}}),
            ev("t3", json!({"type": "user_message", "message": "b"})),
            json!({"timestamp": "t4", "type": "compacted", "payload": {"message": "S2"}}),
            ev("t5", json!({"type": "user_message", "message": "c"})),
        ],
        "",
    );
    let newest = pre_compact_segment(&path, File::open(&path).unwrap(), None, thread).unwrap();
    assert_eq!(newest[0]["id"], format!("codex-compact-{thread}#1"));
    assert!(newest[0]["content"].as_str().unwrap().starts_with("S1\n\n"));
    assert_eq!(newest[1]["content"], "b");
    assert_eq!(newest.len(), 2);
    let first = pre_compact_segment(&path, File::open(&path).unwrap(), Some(&format!("codex-compact-{thread}#1")), thread).unwrap();
    assert_eq!(first.iter().map(|m| m["content"].clone()).collect::<Vec<_>>(), [json!("a")]);
}

#[test]
fn pre_compact_is_jailed_to_codex_sessions_and_the_project() {
    let tmp = tempfile::tempdir().unwrap();
    let ppm = tmp.path().join("ppm");
    let thread = "44444444-4444-4444-8444-444444444444";
    let records = [
        json!({"type": "session_meta", "payload": {"id": thread, "cwd": "/w"}}),
        ev("t1", json!({"type": "user_message", "message": "a"})),
        json!({"timestamp": "t2", "type": "compacted", "payload": {"message": "S1"}}),
    ];
    let inside = write_rollout(&ppm.join("codex-accounts/a/sessions/2026"), &format!("rollout-x-{thread}.jsonl"), &records, "");
    let outside = write_rollout(&tmp.path().join("elsewhere"), &format!("rollout-x-{thread}.jsonl"), &records, "");
    let protected = protected_for(tmp.path());
    let inside_s = inside.to_string_lossy().into_owned();
    assert!(within_codex_sessions(&inside_s, false, &ppm));
    assert!(!within_codex_sessions(&outside.to_string_lossy(), false, &ppm));
    assert!(!within_codex_sessions(&ppm.join("codex-accounts/a/x.jsonl").to_string_lossy(), false, &ppm));
    let got = pre_compact(&inside_s, Some("/w"), None, &ppm, &protected).unwrap();
    assert_eq!(got.iter().map(|m| m["content"].clone()).collect::<Vec<_>>(), [json!("a")]);
    assert!(pre_compact(&inside_s, Some("/other"), None, &ppm, &protected).unwrap().is_empty());
    assert_eq!(pre_compact(&outside.to_string_lossy(), Some("/w"), None, &ppm, &protected).unwrap_err(), "Access denied: not a codex rollout");
    // A link inside the jail to a file outside it is judged by where it leads.
    #[cfg(unix)]
    {
        let link = ppm.join(format!("codex-accounts/a/sessions/2026/rollout-y-{thread}.jsonl"));
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        assert_eq!(pre_compact(&link.to_string_lossy(), Some("/w"), None, &ppm, &protected).unwrap_err(), "Access denied: transcript outside Codex sessions");
    }
}
