//! ppm/334 review: a provider reads its MCP servers when its process or session starts, so a feature switched on
//! between two turns must be named only to a process that has it. Driven through the real chat actor against the fake
//! Claude, Codex and Antigravity CLIs (`tests/e2e/fixtures/send-now-fake-*.py`), each taught to write down the PPM
//! servers it was started with:
//! - Antigravity keeps its ACP session warm between turns with the servers it was opened with, so the tab tools
//!   switched on after the first turn must not be named in the second;
//! - Claude starts a new CLI when its servers change (they are part of the CLI's fingerprint) and Codex a new
//!   app-server every turn, so there the second turn names them, and the process that read it has them.

use super::HEADING;
use crate::chat::socket::{open_for_delivery_provider, set_test_cli};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

const HERE: &str = "here = os.path.dirname(os.path.abspath(__file__))\n";

/// The fake for `provider`, writing `{"pid", "servers": [...]}` to `servers.jsonl` whenever a process (Claude) or a
/// thread or session (Codex, Antigravity) is given its MCP servers.
fn fake(provider: &str) -> String {
    match provider {
        "claude" => include_str!("../../../tests/e2e/fixtures/send-now-fake-claude.py").replacen(
            HERE,
            &format!(
                "{HERE}def _ppm_servers():\n    names = []\n    a = sys.argv[1:]\n    for i, x in enumerate(a):\n        if x == '--mcp-config' and i + 1 < len(a):\n            names += list(json.load(open(a[i + 1]))['mcpServers'].keys())\n    open(os.path.join(here, 'servers.jsonl'), 'a').write(json.dumps({'pid': os.getpid(), 'servers': names}) + '\\n')\n_ppm_servers()\n"
            ),
            1,
        ),
        "codex" => include_str!("../../../tests/e2e/fixtures/send-now-fake-codex.py").replacen(
            "    elif method in (\"thread/start\", \"thread/resume\"):\n",
            "    elif method in (\"thread/start\", \"thread/resume\"):\n        open(os.path.join(here, 'servers.jsonl'), 'a').write(json.dumps({'pid': os.getpid(), 'servers': sorted(k[len('mcp_servers.'):] for k in (p.get('config') or {}) if k.startswith('mcp_servers.'))}) + '\\n')\n",
            1,
        ),
        _ => include_str!("../../../tests/e2e/fixtures/send-now-fake-agy.py").replacen(
            "    elif method in (\"session/new\", \"session/load\"):\n",
            "    elif method in (\"session/new\", \"session/load\"):\n        open(os.path.join(here, 'servers.jsonl'), 'a').write(json.dumps({'pid': os.getpid(), 'servers': [s.get('name') for s in (p.get('mcpServers') or [])]}) + '\\n')\n",
            1,
        ),
    }
}

fn lines(dir: &Path, name: &str) -> Vec<Value> {
    std::fs::read_to_string(dir.join(name))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn set_ai(server: &crate::Server, ai: Value) {
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('ai',?1)", [ai.to_string()]).unwrap();
}

async fn turn_done(events: &mut tokio::sync::broadcast::Receiver<Value>, what: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let ev = tokio::time::timeout_at(deadline, events.recv()).await.unwrap_or_else(|_| panic!("{what}: the turn never ended")).expect("events");
        assert_ne!(ev["type"], "error", "{what}: {ev}");
        if ev["type"] == "done" {
            return;
        }
    }
}

/// Runs the off → on sequence for `provider` and returns the second turn's input, the servers record, and the CLI dir.
async fn off_then_on(provider: &str) -> (String, Vec<Value>, PathBuf, tempfile::TempDir) {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    let server = crate::test_server(tmp.path().join("ppm-home"));
    let sid = {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy()]).unwrap();
        let sid = crate::chat::sessions::insert_session(&db, "demo", "t", provider == "codex").unwrap().0;
        if provider == "antigravity" {
            db.execute("INSERT INTO other_chat_providers(id,provider) VALUES(?1,?2)", rusqlite::params![sid, provider]).unwrap();
        }
        sid
    };
    // Every tab tool off: the first turn's process gets no `ppm-tabs`.
    let off: serde_json::Map<String, Value> = crate::tab_tools::tool_names().into_iter().map(|t| (t, json!(false))).collect();
    set_ai(&server, json!({"share_provider_context": false, "ppm_tools": off}));
    let cli_dir = tmp.path().join("cli");
    std::fs::create_dir_all(&cli_dir).unwrap();
    let cli = cli_dir.join("fake-cli.py");
    crate::test_fakes::write_fake(&cli, &fake(provider));
    set_test_cli(&proj, cli.as_os_str());
    let chat = open_for_delivery_provider(server.clone(), "demo".into(), sid, provider).await.unwrap();
    let mut events = chat.events();
    let send = |text: &str| {
        chat.submit(json!({"type":"message","content":text,"permissionMode":"bypassPermissions","clientMessageId":uuid::Uuid::new_v4().to_string(),"_fromUserSocket":true}))
            .unwrap();
    };
    send("first");
    turn_done(&mut events, "first").await;
    // The tab tools on (their defaults) between the two turns.
    set_ai(&server, json!({"share_provider_context": false}));
    send("second");
    turn_done(&mut events, "second").await;
    let inputs = lines(&cli_dir, "inputs.jsonl");
    assert_eq!(inputs.len(), 2, "{provider}: {inputs:?}");
    let second = inputs[1]["text"].as_str().unwrap().to_owned();
    let first = inputs[0]["text"].as_str().unwrap();
    assert!(!first.contains("open_url"), "{provider}: the tab tools were off in the first turn:\n{first}");
    (second, lines(&cli_dir, "servers.jsonl"), cli_dir, tmp)
}

fn has_tabs(record: &Value) -> bool {
    record["servers"].as_array().into_iter().flatten().any(|s| s == "ppm-tabs" || s == "ppm_tabs")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_warm_antigravity_session_is_never_told_of_tools_switched_on_after_it_opened() {
    let (second, servers, _, _tmp) = off_then_on("antigravity").await;
    assert_eq!(servers.len(), 1, "the second turn must reuse the warm ACP session: {servers:?}");
    assert!(!has_tabs(&servers[0]), "{servers:?}");
    assert!(!second.contains("open_url") && !second.contains("run_in_terminal"), "a tool the session lacks was named:\n{second}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_claude_cli_started_after_the_switch_is_told_and_has_the_tools() {
    let (second, servers, cli_dir, _tmp) = off_then_on("claude").await;
    let inputs = lines(&cli_dir, "inputs.jsonl");
    let pid = &inputs[1]["pid"];
    let process = servers.iter().rev().find(|s| &s["pid"] == pid).unwrap_or_else(|| panic!("no record for pid {pid}: {servers:?}"));
    assert!(second.contains(HEADING) && second.contains("open_url"), "{second}");
    assert!(has_tabs(process), "the CLI that read the second turn must have ppm-tabs: {servers:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_codex_turn_after_the_switch_is_told_and_its_app_server_has_the_tools() {
    let (second, servers, _, _tmp) = off_then_on("codex").await;
    assert_eq!(servers.len(), 2, "one thread start or resume per turn: {servers:?}");
    assert!(!has_tabs(&servers[0]) && has_tabs(&servers[1]), "{servers:?}");
    assert!(second.contains(HEADING) && second.contains("open_url"), "{second}");
}
