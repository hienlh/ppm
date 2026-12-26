//! Batch D (ppm/89): a turn PPM opened with nobody in it raises no card at any door. These pin the Antigravity door
//! (`session/request_permission`) against a stand-in `agy`: refused without a card in such a turn, still a card in a turn
//! the user opened. Rewritten from rust-rewrite 811add40c, whose `live_mode_tests` fixture this branch does not have.

use super::*;
use std::time::Duration;

/// Antigravity (ACP): a prompt holding `ASK` asks `session/request_permission` for `make build` (or for the rest of the
/// line after `CMD:`) and ends its turn once
/// answered (or on `session/cancel`); every message PPM sends is written to `requests.jsonl`.
const FAKE_AGY_PERMISSION: &str = r#"#!/usr/bin/python3
import json, os, sys, uuid
here = os.path.dirname(os.path.abspath(__file__))
def send(o):
    sys.stdout.write(json.dumps(o) + "\n"); sys.stdout.flush()
held = None
for line in sys.stdin:
    m = json.loads(line)
    with open(os.path.join(here, "requests.jsonl"), "a") as f:
        f.write(json.dumps(m) + "\n")
    rid, method, p = m.get("id"), m.get("method"), m.get("params") or {}
    if method is None and rid == "perm-1":
        if held is not None:
            send({"jsonrpc": "2.0", "id": held, "result": {"stopReason": "end_turn"}}); held = None
        continue
    if method == "session/cancel":
        if held is not None:
            send({"jsonrpc": "2.0", "id": held, "result": {"stopReason": "cancelled"}}); held = None
        continue
    if rid is None or method is None:
        continue
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": 1, "agentCapabilities": {}, "agentInfo": {"name": "fake", "version": "1"}}})
    elif method in ("session/new", "session/load"):
        sid = p.get("sessionId") or str(uuid.uuid4())
        send({"jsonrpc": "2.0", "id": rid, "result": {"sessionId": sid, "models": {"currentModelId": "fake", "availableModels": [{"modelId": "fake", "name": "Fake"}]}, "modes": {"currentModeId": "default"}}})
    elif method == "session/prompt":
        text = "\n".join(b.get("text", "") for b in (p.get("prompt") or []) if b.get("type") == "text")
        if "ASK" in text:
            held = rid
            cmd = text.split("CMD:", 1)[1].split("\n", 1)[0].strip() if "CMD:" in text else "make build"
            send({"jsonrpc": "2.0", "id": "perm-1", "method": "session/request_permission", "params": {"sessionId": p.get("sessionId"),
                "toolCall": {"toolCallId": "t-1", "title": cmd, "kind": "execute", "rawInput": {"command": cmd}},
                "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"}, {"optionId": "no", "name": "Reject", "kind": "reject_once"}]}})
        else:
            send({"jsonrpc": "2.0", "id": rid, "result": {"stopReason": "end_turn"}})
    else:
        send({"jsonrpc": "2.0", "id": rid, "result": {}})
"#;

struct Fixture {
    _tmp: tempfile::TempDir,
    _server: Server,
    chat: DeliveryChat,
    events: broadcast::Receiver<Value>,
    cli_dir: PathBuf,
}

async fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    let server = crate::test_server(tmp.path().join("ppm-home"));
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy()]).unwrap();
    let sid = crate::chat::sessions::insert_session(&db, "demo", "t", false).unwrap().0;
    db.execute("INSERT INTO other_chat_providers(id,provider) VALUES(?1,'antigravity')", [&sid]).unwrap();
    let cli_dir = tmp.path().join("cli");
    std::fs::create_dir_all(&cli_dir).unwrap();
    let cli = cli_dir.join("fake-agy.py");
    crate::test_fakes::write_fake(&cli, FAKE_AGY_PERMISSION);
    set_test_cli(&proj, cli.as_os_str());
    let chat = open_for_delivery_provider(server.clone(), "demo".into(), sid, "antigravity").await.unwrap();
    let events = chat.events();
    Fixture { _tmp: tmp, _server: server, chat, events, cli_dir }
}

impl Fixture {
    fn requests(&self) -> Vec<Value> {
        std::fs::read_to_string(self.cli_dir.join("requests.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }
    /// The permission answer the stand-in was sent, once it was sent.
    fn answer(&self) -> Option<Value> {
        self.requests().into_iter().find(|r| r["id"] == "perm-1" && r.get("method").is_none()).map(|r| r["result"].clone())
    }
    async fn until_answer(&self) -> Value {
        for _ in 0..300 {
            if let Some(answer) = self.answer() {
                return answer;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("agy was never answered: {:?}", self.requests());
    }
    async fn until(&mut self, what: &str, mut done: impl FnMut(&Value) -> bool) -> Value {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let ev = tokio::time::timeout_at(deadline, self.events.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
                .expect("events");
            if done(&ev) {
                return ev;
            }
        }
    }
    async fn idle(&self) {
        for _ in 0..300 {
            if self.chat.state()["phase"] == "idle" {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("never idle: {}", self.chat.state());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_antigravity_turn_ppm_opened_with_nobody_in_it_rejects_its_permission_without_a_card() {
    let mut f = fixture().await;
    f.chat
        .submit(json!({"type":"message","content":"ASK may I","permissionMode":"default","clientMessageId":"c-1","_systemTurn":true,"_unattendedTurn":true}))
        .unwrap();
    assert_eq!(f.until_answer().await, json!({"outcome":{"outcome":"selected","optionId":"no"}}));
    f.idle().await;
    let mut seen = Vec::new();
    while let Ok(ev) = f.events.try_recv() {
        seen.push(ev);
    }
    assert!(seen.iter().all(|e| e["type"] != "approval_request"), "{seen:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_antigravity_turn_the_user_opened_still_shows_its_permission_card() {
    let mut f = fixture().await;
    f.chat
        .submit(json!({"type":"message","content":"ASK may I","permissionMode":"default","clientMessageId":"c-1","_fromUserSocket":true}))
        .unwrap();
    f.until("the card", |e| e["type"] == "approval_request").await;
    assert!(!f.chat.state()["pendingApproval"].is_null());
    assert_eq!(f.answer(), None, "answered before the user");
    f.chat.submit(json!({"type":"cancel"})).unwrap();
    f.idle().await;
}

/// The machine guard judges an Antigravity command as it does Claude's and Codex's, Bypass included: one that opens
/// PPM's live database is rejected without a card; an ordinary one still runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn machine_guard_refuses_an_antigravity_command_even_in_bypass() {
    let mut f = fixture().await;
    let live_db = f._server.home.join("ppm-rs.db");
    f.chat
        .submit(json!({"type":"message","content":format!("ASK CMD:sqlite3 {} .tables", live_db.display()),"permissionMode":"bypassPermissions","clientMessageId":"c-1","_fromUserSocket":true}))
        .unwrap();
    assert_eq!(f.until_answer().await, json!({"outcome":{"outcome":"selected","optionId":"no"}}));
    f.idle().await;
    let mut seen = Vec::new();
    while let Ok(ev) = f.events.try_recv() {
        seen.push(ev);
    }
    assert!(seen.iter().all(|e| e["type"] != "approval_request"), "{seen:?}");

    let ordinary = fixture().await;
    ordinary
        .chat
        .submit(json!({"type":"message","content":"ASK CMD:make build","permissionMode":"bypassPermissions","clientMessageId":"c-1","_fromUserSocket":true}))
        .unwrap();
    assert_eq!(ordinary.until_answer().await, json!({"outcome":{"outcome":"selected","optionId":"yes"}}));
    ordinary.idle().await;
}
