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
    let newest = pre_compact_segment(&path, &Snapshot::open(&path).unwrap(), None, None).unwrap().unwrap();
    assert_eq!(newest[0]["id"], format!("codex-compact-{thread}#1"));
    assert!(newest[0]["content"].as_str().unwrap().starts_with("S1\n\n"));
    assert_eq!(newest[1]["content"], "b");
    assert_eq!(newest.len(), 2);
    let first = pre_compact_segment(&path, &Snapshot::open(&path).unwrap(), None, Some(&format!("codex-compact-{thread}#1"))).unwrap().unwrap();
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

// ---- a rollout that changes while it is read

/// Runs `f` at each checkpoint of the reads on this thread until dropped.
struct AtCheckpoint;

impl AtCheckpoint {
    fn new(f: impl FnMut(&str) + 'static) -> Self {
        CHECKPOINT.with(|h| *h.borrow_mut() = Some(Box::new(f)));
        AtCheckpoint
    }
}

impl Drop for AtCheckpoint {
    fn drop(&mut self) {
        CHECKPOINT.with(|h| *h.borrow_mut() = None);
    }
}

fn append(path: &Path, records: &[Value]) {
    let mut f = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    for r in records {
        writeln!(f, "{r}").unwrap();
    }
}

/// Truncates and rewrites the same file, as a writer that does not rename would.
fn rewrite_in_place(path: &Path, records: &[Value]) {
    let mut f = std::fs::OpenOptions::new().write(true).truncate(true).open(path).unwrap();
    for r in records {
        writeln!(f, "{r}").unwrap();
    }
}

/// Replaces the file the path names, as a rename over it does.
fn replace_path(path: &Path, records: &[Value]) {
    let next = path.with_extension("next");
    write_rollout(path.parent().unwrap(), next.file_name().unwrap().to_str().unwrap(), records, "");
    std::fs::rename(&next, path).unwrap();
}

/// Messages with the compact card's clock reading taken out.
fn masked(mut messages: Vec<Value>) -> Vec<Value> {
    for m in &mut messages {
        if m["id"].as_str().is_some_and(|id| id.starts_with("codex-compact-")) {
            m["timestamp"] = json!("@now");
        }
    }
    messages
}

const T: &str = "55555555-5555-4555-8555-555555555555";

fn thread_a(cwd: &str) -> Vec<Value> {
    vec![
        json!({"type": "session_meta", "payload": {"id": T, "cwd": cwd}}),
        ev("t1", json!({"type": "user_message", "message": "a1"})),
        json!({"timestamp": "t2", "type": "compacted", "payload": {"message": "SA"}}),
        ev("t3", json!({"type": "user_message", "message": "a2"})),
        resp("t4", json!({"type": "function_call", "name": "shell", "call_id": "c1", "arguments": "{\"command\":[\"ls\"]}"})),
        resp("t5", json!({"type": "function_call_output", "call_id": "c1", "output": "x"})),
        ev("t6", json!({"type": "agent_message", "message": "done a"})),
    ]
}

/// Another thread's text under the same id: another project, other summaries, item records.
fn thread_b(cwd: &str) -> Vec<Value> {
    vec![
        json!({"type": "session_meta", "payload": {"id": T, "cwd": cwd}}),
        ev("u1", json!({"type": "user_message", "message": "b1"})),
        json!({"timestamp": "u2", "type": "compacted", "payload": {"message": "SB1"}}),
        json!({"timestamp": "u3", "type": "compacted", "payload": {"message": "SB2"}}),
        ev("u4", json!({"type": "user_message", "message": "b2"})),
        item("u5", json!({"type": "CommandExecution", "id": "k", "command": "pwd", "aggregated_output": "/", "exit_code": 0, "status": "completed"})),
    ]
}

/// What appending after the survey would have changed: a new compaction (the card and the restart) and the first item record
/// (where tool calls are read from).
fn appended() -> Vec<Value> {
    vec![
        json!({"timestamp": "t7", "type": "compacted", "payload": {"message": "SA2"}}),
        ev("t8", json!({"type": "user_message", "message": "a3"})),
        item("t9", json!({"type": "CommandExecution", "id": "k", "command": "pwd", "aggregated_output": "/", "exit_code": 0, "status": "completed"})),
    ]
}

fn folder_with(records: &[Value]) -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let path = write_rollout(&tmp.path().join("sessions/2026/12/04"), &format!("rollout-2026-12-04T00-00-00-{T}.jsonl"), records, "");
    (tmp, path)
}

fn read_folder(tmp: &tempfile::TempDir, full: bool) -> Vec<Value> {
    masked(folder_messages(&tmp.path().join("sessions"), T, Some("/w"), full, &protected_for(tmp.path())).0)
}

#[test]
fn a_folder_read_keeps_to_the_rollout_it_chose_when_the_path_is_replaced() {
    for stage in ["opened", "surveyed"] {
        let (tmp, path) = folder_with(&thread_a("/w"));
        let before = read_folder(&tmp, false);
        assert_eq!(before[0]["content"].as_str().unwrap().split("\n").next(), Some("SA"));
        let swap = path.clone();
        let mut done = false;
        let _hook = AtCheckpoint::new(move |at| {
            if at == stage && !done {
                done = true;
                replace_path(&swap, &thread_b("/other"));
            }
        });
        assert_eq!(read_folder(&tmp, false), before, "replaced at {stage}");
    }
}

#[test]
fn a_folder_read_does_not_see_an_append_between_its_passes() {
    for (stage, full) in [("opened", false), ("surveyed", false), ("opened", true), ("surveyed", true)] {
        let (tmp, path) = folder_with(&thread_a("/w"));
        let before = read_folder(&tmp, full);
        let grown = path.clone();
        let mut done = false;
        let _hook = AtCheckpoint::new(move |at| {
            if at == stage && !done {
                done = true;
                append(&grown, &appended());
            }
        });
        assert_eq!(read_folder(&tmp, full), before, "append at {stage}, full={full}");
    }
}

#[test]
fn a_folder_read_rewritten_in_place_between_its_passes_reads_it_again_whole() {
    let (tmp, path) = folder_with(&thread_a("/w"));
    rewrite_in_place(&path, &thread_b("/w"));
    let rewritten = read_folder(&tmp, false);
    rewrite_in_place(&path, &thread_a("/w"));
    let opened = std::rc::Rc::new(std::cell::Cell::new(0));
    let (seen, target) = (opened.clone(), path.clone());
    let _hook = AtCheckpoint::new(move |at| {
        if at == "opened" {
            seen.set(seen.get() + 1);
        }
        if at == "surveyed" && seen.get() == 1 {
            rewrite_in_place(&target, &thread_b("/w"));
        }
    });
    assert_eq!(read_folder(&tmp, false), rewritten);
    assert_eq!(opened.get(), 2);
}

#[test]
fn a_folder_read_rewritten_into_another_project_answers_nothing() {
    let (tmp, path) = folder_with(&thread_a("/w"));
    let target = path.clone();
    let mut done = false;
    let _hook = AtCheckpoint::new(move |at| {
        if at == "surveyed" && !done {
            done = true;
            rewrite_in_place(&target, &thread_b("/other"));
        }
    });
    assert!(read_folder(&tmp, false).is_empty());
}

#[test]
fn a_subagent_read_keeps_to_its_rollout_and_its_snapshot() {
    let child = "66666666-6666-4666-8666-666666666666";
    let child_records = move |text: &str| {
        vec![
            json!({"type": "session_meta", "payload": {"id": child, "cwd": "/w", "parent_thread_id": T}}),
            ev("c1", json!({"type": "agent_message", "message": text})),
        ]
    };
    let parent = vec![
        json!({"type": "session_meta", "payload": {"id": T, "cwd": "/w"}}),
        ev("t1", json!({"type": "user_message", "message": "a"})),
        item("t2", json!({"type": "SubAgentActivity", "agent_thread_id": child, "agent_path": "/root/x", "kind": "started"})),
        item("t3", json!({"type": "SubAgentActivity", "agent_thread_id": child, "agent_path": "/root/x", "kind": "completed"})),
    ];
    for (stage, change) in [("opened", "replace"), ("surveyed", "append")] {
        let (tmp, _) = folder_with(&parent);
        let child_path = write_rollout(&tmp.path().join("sessions/2026/12/04"), &format!("rollout-2026-12-04T00-00-01-{child}.jsonl"), &child_records("first"), "");
        let before = read_folder(&tmp, false);
        assert_eq!(before[1]["events"][1]["output"], "first");
        let mut count = 0;
        let _hook = AtCheckpoint::new(move |at| {
            if at != stage {
                return;
            }
            count += 1;
            // The parent's checkpoint comes first, the child's second.
            if count == 2 {
                match change {
                    "replace" => replace_path(&child_path, &child_records("second")),
                    _ => append(&child_path, &[ev("c2", json!({"type": "agent_message", "message": "second"}))]),
                }
            }
        });
        assert_eq!(read_folder(&tmp, false), before, "{change} at {stage}");
    }
}

fn pre_compact_fixture(records: &[Value]) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let ppm = tmp.path().join("ppm");
    let path = write_rollout(&ppm.join("codex-accounts/a/sessions/2026"), &format!("rollout-x-{T}.jsonl"), records, "");
    (tmp, ppm, path)
}

fn read_pre_compact(tmp: &tempfile::TempDir, ppm: &Path, path: &Path, before: Option<&str>) -> Result<Vec<Value>, String> {
    pre_compact(&path.to_string_lossy(), Some("/w"), before, ppm, &protected_for(tmp.path())).map(masked)
}

#[test]
fn a_pre_compact_read_keeps_to_the_file_it_opened() {
    let newest = format!("codex-compact-{T}#2");
    let mut two = thread_a("/w");
    two.extend(appended()[..2].to_vec());
    for stage in ["opened", "surveyed"] {
        let (tmp, ppm, path) = pre_compact_fixture(&two);
        let before = read_pre_compact(&tmp, &ppm, &path, Some(&newest)).unwrap();
        assert_eq!(before[0]["content"].as_str().unwrap().split("\n").next(), Some("SA"));
        let swap = path.clone();
        let mut done = false;
        let _hook = AtCheckpoint::new(move |at| {
            if at == stage && !done {
                done = true;
                replace_path(&swap, &thread_b("/other"));
            }
        });
        assert_eq!(read_pre_compact(&tmp, &ppm, &path, Some(&newest)), Ok(before), "replaced at {stage}");
    }
}

#[test]
fn a_pre_compact_read_does_not_see_an_append_between_its_passes() {
    // The newest boundary, and the parser's mode, are those of the length the file had when it was opened.
    for stage in ["opened", "surveyed"] {
        for asked in [None, Some(format!("codex-compact-{T}#1"))] {
            let (tmp, ppm, path) = pre_compact_fixture(&thread_a("/w"));
            let before = read_pre_compact(&tmp, &ppm, &path, asked.as_deref()).unwrap();
            assert_eq!(before.iter().map(|m| m["content"].clone()).collect::<Vec<_>>(), [json!("a1")]);
            let grown = path.clone();
            let mut done = false;
            let _hook = AtCheckpoint::new(move |at| {
                if at == stage && !done {
                    done = true;
                    append(&grown, &appended());
                }
            });
            assert_eq!(read_pre_compact(&tmp, &ppm, &path, asked.as_deref()), Ok(before), "append at {stage}, asked {asked:?}");
        }
    }
}

#[test]
fn a_pre_compact_read_rewritten_in_place_reads_it_again_or_gives_up() {
    let (tmp, ppm, path) = pre_compact_fixture(&thread_a("/w"));
    rewrite_in_place(&path, &thread_b("/w"));
    let rewritten = read_pre_compact(&tmp, &ppm, &path, None).unwrap();
    assert_eq!(rewritten[0]["content"].as_str().unwrap().split("\n").next(), Some("SB1"));
    rewrite_in_place(&path, &thread_a("/w"));
    {
        let target = path.clone();
        let mut done = false;
        let _hook = AtCheckpoint::new(move |at| {
            if at == "surveyed" && !done {
                done = true;
                rewrite_in_place(&target, &thread_b("/w"));
            }
        });
        assert_eq!(read_pre_compact(&tmp, &ppm, &path, None), Ok(rewritten));
    }
    // A file rewritten under every attempt is an error, never a mix.
    let target = path.clone();
    let mut flip = false;
    let _hook = AtCheckpoint::new(move |at| {
        if at == "surveyed" {
            flip = !flip;
            rewrite_in_place(&target, &if flip { thread_a("/w") } else { thread_b("/w") });
        }
    });
    assert_eq!(read_pre_compact(&tmp, &ppm, &path, None), Err("Transcript changed while it was read".into()));
}

/// The child check looks for a rollout it has not found every minute: with no file named for the thread, each look reads
/// every header, so a kept index reads a rollout again only once its size or modification time moved.
#[test]
fn an_indexed_search_reads_a_rollout_header_again_only_once_the_file_changed() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("sessions");
    let header = |id: &str| json!({"type": "session_meta", "payload": {"id": id, "cwd": "/w"}});
    // Named for no thread, so only the header says whose it is.
    let path = write_rollout(&dir, "rollout-2026-12-12T10-00-00-other.jsonl", &[header("t-wont")], "");
    let index = Arc::new(Mutex::new(HeaderIndex::default()));
    assert_eq!(find_rollout_indexed(&dir, "t-want", "/w", &index), None);
    // Same size and time, another header of the same length: the kept one answers, so the file was not read again.
    let at = std::fs::metadata(&path).unwrap().modified().unwrap();
    write_rollout(&dir, "rollout-2026-12-12T10-00-00-other.jsonl", &[header("t-want")], "");
    File::options().write(true).open(&path).unwrap().set_modified(at).unwrap();
    assert_eq!(find_rollout_indexed(&dir, "t-want", "/w", &index), None);
    assert_eq!(find_rollout(&dir, "t-want", "/w"), Some(path.clone()), "without the index the header is read");
    // Its time moved: read again.
    File::options().write(true).open(&path).unwrap().set_modified(at + std::time::Duration::from_secs(5)).unwrap();
    assert_eq!(find_rollout_indexed(&dir, "t-want", "/w", &index), Some(path));
}

#[test]
fn a_reopened_mcp_call_is_the_card_the_live_turn_showed() {
    let call = json!({"type": "McpToolCall", "id": "m1", "server": "ppm_tabs", "tool": "memory_read", "status": "completed",
        "arguments": {"id": "m-1", "token": "abcdefghijklmnop"}, "result": {"content": [{"type": "text", "text": "body"}]}});
    let out = run(&[ev("t1", json!({"type": "user_message", "message": "go"})), item("t2", call)], Mode::default());
    let events = out[1]["events"].as_array().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0], json!({"type": "tool_use", "tool": "ppm_tabs:memory_read", "toolUseId": "m1",
        "input": {"server": "ppm_tabs", "tool": "memory_read", "arguments": {"id": "m-1", "token": "***"}}}));
    assert_eq!(events[1]["output"], "body");
    assert_eq!(events[1]["isError"], false);
}

#[test]
fn a_reopened_mcp_result_is_its_text_with_no_picture_data_and_a_failure_keeps_its_reason() {
    let call = |id: &str, extra: Value| {
        let mut call = json!({"type": "McpToolCall", "id": id, "server": "ppm_tabs", "tool": "open_preview", "status": "completed", "arguments": {}});
        call.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        item("t2", call)
    };
    let picture = json!({"result": {"content": [{"type": "text", "text": "2 problems"}, {"type": "image", "mimeType": "image/png", "data": "iVBORw0KGgo"}]}});
    let failed = json!({"status": "failed", "error": {"message": "No memory m-9"}});
    let out = run(&[ev("t1", json!({"type": "user_message", "message": "go"})), call("m1", picture), call("m2", failed)], Mode::default());
    let events = out[1]["events"].as_array().unwrap();
    assert_eq!(events[1]["output"], "2 problems\n[image image/png]");
    assert_eq!(events[3]["output"], r#"{"message":"No memory m-9"}"#);
    assert_eq!(events[3]["isError"], true);
}

/// The events the web decides a call's state from (ppm/289): `tests/web/chat-run.test.tsx` reads the same file.
#[test]
fn calls_that_carry_no_result_are_emitted_as_the_web_tests_read_them() {
    let cases: Value = serde_json::from_str(include_str!("../../../../tests/fixtures/codex-calls-without-results.json")).unwrap();
    for (name, case) in cases.as_object().unwrap() {
        let records = case["rollout"].as_array().unwrap();
        let events: Vec<Value> = if name.starts_with("window") || name.ends_with("Window") {
            let mut parser = RolloutTailParser::default();
            records.iter().flat_map(|r| parser.feed_line(&r.to_string()).events).map(|e| e.ev).collect()
        } else {
            run(records, Mode::default()).iter().flat_map(|m| m["events"].as_array().cloned().unwrap_or_default()).collect()
        };
        assert_eq!(&Value::Array(events), &case["events"], "{name}");
    }
}
