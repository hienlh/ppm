//! Through a real chat turn: a fake Claude CLI reads its `--mcp-config` files when it starts (each holds its server
//! and token), and by the time the turn's message reaches it they are gone, as they still are once its CLI is kept for
//! the next turn. Nothing holding a token is left directly in the PPM directory.

use crate::chat::socket::{open_for_delivery, set_test_cli};
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;

const FAKE_CLI: &str = r#"#!/usr/bin/env python3
import json, os, sys
here = os.path.dirname(os.path.abspath(__file__))
args = sys.argv[1:]
paths = [args[i + 1] for i, a in enumerate(args) if a == "--mcp-config" and i + 1 < len(args)]
seen = {}
for p in paths:
    try:
        seen[p] = json.load(open(p))
    except Exception as e:
        seen[p] = "unreadable: " + str(e)
open(os.path.join(here, "at-start.json"), "w").write(json.dumps(seen))
if FAIL:
    sys.stderr.write("Error: the fake refuses to start\n")
    sys.exit(3)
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
    open(os.path.join(here, "after-init.json"), "w").write(json.dumps({p: os.path.exists(p) for p in paths}))
    sid = m["session_id"]
    send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "a1",
          "message": {"id": "m1", "role": "assistant", "content": [{"type": "text", "text": "ok"}]}})
    send({"type": "result", "subtype": "success", "session_id": sid, "is_error": False, "result": "ok"})
"#;

struct Turn {
    _tmp: tempfile::TempDir,
    /// Kept open while the test looks: its CLI stays parked with this turn's accesses.
    _chat: crate::chat::socket::DeliveryChat,
    server: crate::Server,
    cli_dir: std::path::PathBuf,
    events: Vec<Value>,
}

async fn run_turn(fail: bool) -> Turn {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    let server = crate::test_server(tmp.path().join("ppm-home"));
    let sid = {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy()]).unwrap();
        let ai = json!({"share_provider_context": false, "ppm_tools": {"create_session": true, "send_to_session": true}});
        db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('ai',?1)", [ai.to_string()]).unwrap();
        crate::chat::sessions::insert_session(&db, "demo", "t", false).unwrap().0
    };
    let cli_dir = tmp.path().join("cli");
    std::fs::create_dir_all(&cli_dir).unwrap();
    let cli = cli_dir.join("fake-claude.py");
    crate::test_fakes::write_fake(&cli, &FAKE_CLI.replace("if FAIL:", if fail { "if True:" } else { "if False:" }));
    set_test_cli(&proj, cli.as_os_str());
    let chat = open_for_delivery(server.clone(), "demo".into(), sid).await.unwrap();
    let mut rx = chat.events();
    chat.submit(json!({"type":"message","content":"hi","_fromUserSocket":true,"clientMessageId":uuid::Uuid::new_v4().to_string()})).unwrap();
    let mut events = Vec::new();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(30), rx.recv()).await.expect("the turn ends").expect("recv");
        let end = ev["type"] == "done" || (fail && ev["type"] == "error");
        events.push(ev);
        if end {
            break;
        }
    }
    Turn { _tmp: tmp, _chat: chat, server, cli_dir, events }
}

fn at_start(t: &Turn) -> serde_json::Map<String, Value> {
    let seen: Value = serde_json::from_str(&std::fs::read_to_string(t.cli_dir.join("at-start.json")).unwrap()).unwrap();
    seen.as_object().cloned().unwrap()
}

/// Every top-level file of the PPM directory that holds a bearer header: there must be none.
fn tokens_left_in_home(home: &Path) -> Vec<String> {
    std::fs::read_dir(home)
        .unwrap()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter(|e| std::fs::read(e.path()).is_ok_and(|b| String::from_utf8_lossy(&b).contains("\"Bearer ")))
        .map(|e| e.path().display().to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_turns_mcp_config_files_are_gone_once_its_cli_answered() {
    let t = run_turn(false).await;
    assert!(t.events.iter().all(|e| e["type"] != "error"), "{:?}", t.events);
    let seen = at_start(&t);
    assert!(!seen.is_empty(), "the CLI was given its PPM servers");
    for (path, config) in &seen {
        assert!(Path::new(path).starts_with(t.server.home.join(crate::mcp_handoff::DIR)), "{path}");
        let servers = config["mcpServers"].as_object().unwrap_or_else(|| panic!("{path}: {config}"));
        for (name, server) in servers {
            assert!(server["headers"]["Authorization"].as_str().is_some_and(|a| a.starts_with("Bearer ")), "{name}");
        }
    }
    assert!(seen.values().any(|c| c["mcpServers"].get("ppm-tabs").is_some()), "{seen:?}");
    let after: Value = serde_json::from_str(&std::fs::read_to_string(t.cli_dir.join("after-init.json")).unwrap()).unwrap();
    assert!(after.as_object().unwrap().values().all(|v| v == false), "gone before the message reached the CLI: {after}");
    // The CLI is kept for the next turn with its accesses: their files stay gone.
    assert!(seen.keys().all(|p| !Path::new(p).exists()));
    assert_eq!(tokens_left_in_home(&t.server.home), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cli_that_fails_to_start_leaves_no_mcp_config_file() {
    let t = run_turn(true).await;
    let seen = at_start(&t);
    assert!(!seen.is_empty(), "the CLI read its files before it failed");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while seen.keys().any(|p| Path::new(p).exists()) {
        assert!(tokio::time::Instant::now() < deadline, "the files outlived the failed start: {:?}", seen.keys());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(tokens_left_in_home(&t.server.home), Vec::<String>::new());
}
