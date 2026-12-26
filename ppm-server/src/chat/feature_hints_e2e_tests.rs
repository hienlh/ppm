//! ppm/334 end to end: a person asks an ordinary project chat for UI mockups; the turn goes through the real chat actor
//! to a fake Claude CLI, which records the prompt it was handed and the PPM MCP servers it was started with. The prompt
//! carries the "PPM features" entry with the Design line, and every server that entry's lines need was given to the CLI.
//! Whether a real model then opens a design is not tested here.

use super::{HEADING, MAX_CHARS};
use crate::chat::socket::{open_for_delivery, set_test_cli};
use serde_json::{json, Value};
use std::time::Duration;

/// Writes the user message's content to `prompt.json` and the `mcpServers` names of every `--mcp-config` file to
/// `servers.json`, then answers.
const FAKE_CLI: &str = r#"#!/usr/bin/env python3
import json, os, sys
here = os.path.dirname(os.path.abspath(__file__))
servers = []
args = sys.argv[1:]
for i, a in enumerate(args):
    if a == "--mcp-config" and i + 1 < len(args):
        try:
            servers += list(json.load(open(args[i + 1]))["mcpServers"].keys())
        except Exception as e:
            servers.append("unreadable:" + str(e))
open(os.path.join(here, "servers.json"), "w").write(json.dumps(servers))
def send(o):
    sys.stdout.write(json.dumps(o) + "\n"); sys.stdout.flush()
def read():
    line = sys.stdin.readline()
    if not line: sys.exit(0)
    return json.loads(line)
first = read()
send({"type": "control_response", "response": {"subtype": "success", "request_id": first["request_id"], "response": {}}})
while True:
    m = read()
    if m.get("type") == "control_request":
        send({"type": "control_response", "response": {"subtype": "success", "request_id": m["request_id"], "response": {}}})
        continue
    if m.get("type") != "user": continue
    open(os.path.join(here, "prompt.json"), "w").write(json.dumps(m["message"]["content"]))
    sid = m["session_id"]
    send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "a1",
          "message": {"id": "m1", "role": "assistant", "content": [{"type": "text", "text": "ok"}]}})
    send({"type": "result", "subtype": "success", "session_id": sid, "is_error": False, "result": "ok"})
"#;

fn text_of(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        blocks => blocks.as_array().into_iter().flatten().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join(""),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mockup_request_reaches_the_cli_with_the_design_line_and_the_servers_it_names() {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    let server = crate::test_server(tmp.path().join("ppm-home"));
    let sid = {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy()]).unwrap();
        // Design and the other chats' tools on, the user's own instructions and memories out of the turn.
        let ai = json!({"share_provider_context": false, "ppm_tools": {"create_session": true, "design_screenshot": true, "send_to_session": true}});
        db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('ai',?1)", [ai.to_string()]).unwrap();
        crate::chat::sessions::insert_session(&db, "demo", "t", false).unwrap().0
    };
    let cli_dir = tmp.path().join("cli");
    std::fs::create_dir_all(&cli_dir).unwrap();
    let cli = cli_dir.join("fake-claude.py");
    crate::test_fakes::write_fake(&cli, FAKE_CLI);
    set_test_cli(&proj, cli.as_os_str());

    let chat = open_for_delivery(server.clone(), "demo".into(), sid.clone()).await.unwrap();
    let mut events = chat.events();
    let ask = "làm vài mẫu giao diện cho trang X";
    chat.submit(json!({"type":"message","content":ask,"_fromUserSocket":true,"clientMessageId":uuid::Uuid::new_v4().to_string()}))
        .unwrap();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(30), events.recv()).await.expect("the turn ends").expect("recv");
        if ev["type"] == "done" {
            break;
        }
        assert_ne!(ev["type"], "error", "{ev}");
    }

    let sent: Value = serde_json::from_str(&std::fs::read_to_string(cli_dir.join("prompt.json")).unwrap()).unwrap();
    let prompt = text_of(&sent);
    let start = prompt.find(HEADING).unwrap_or_else(|| panic!("no features entry in the prompt:\n{prompt}"));
    let entry: String = prompt[start..].split("\n\n").next().unwrap().to_owned();
    eprintln!("features entry the CLI received ({} chars):\n{entry}", entry.chars().count());
    assert!(entry.chars().count() <= MAX_CHARS, "{entry}");
    assert!(entry.contains("làm mẫu giao diện") && entry.contains("design_create {title}"), "{entry}");
    assert!(entry.contains("create_session") && entry.contains("design_screenshot"), "{entry}");
    assert!(entry.contains("AskUserQuestion") && !entry.contains("report_to_assistant"), "{entry}");
    assert!(prompt.find(ask).is_some_and(|at| at > start), "the user's words come after the context: {prompt}");

    // The servers the entry's lines need were given to the CLI.
    let servers: Vec<String> = serde_json::from_str(&std::fs::read_to_string(cli_dir.join("servers.json")).unwrap()).unwrap();
    assert!(servers.iter().any(|s| s == "ppm-sessions"), "{servers:?}");
    assert!(servers.iter().any(|s| s == "ppm-tabs"), "{servers:?}");
}
