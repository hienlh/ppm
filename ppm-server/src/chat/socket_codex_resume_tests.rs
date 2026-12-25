//! A Codex thread is resumed without its history (`excludeTurns`): a long chat's history does not fit the one line an
//! app-server answer may take (`codex.rs`), and PPM reads history from the rollout, never from this answer.

use super::*;
use std::time::Duration;

/// Writes every request to `requests.jsonl`. `thread/start` leaves a rollout in `CODEX_HOME` for an account switch to
/// copy. With a file `big` beside it, a resume that asks for the history gets it, in one line over 50 MiB. With a file
/// `limit`, the first account to be sent a turn is refused for its usage limit.
const FAKE_CODEX: &str = r#"#!/usr/bin/python3
import json, os, sys
here = os.path.dirname(os.path.abspath(__file__))
home = os.environ.get("CODEX_HOME", "")
def emit(o):
    print(json.dumps(o), flush=True)
def flag(name):
    return os.path.exists(os.path.join(here, name))
thread = None
for line in sys.stdin:
    req = json.loads(line)
    with open(os.path.join(here, "requests.jsonl"), "a") as f:
        f.write(json.dumps(dict(req, home=home)) + "\n")
    rid, method, p = req.get("id"), req.get("method"), req.get("params") or {}
    if rid is None or method is None:
        continue
    if method == "config/read":
        emit({"id": rid, "result": {"config": {}}})
    elif method == "thread/start":
        thread = "0199aaaa-0000-7000-8000-000000000291"
        if home:
            day = os.path.join(home, "sessions", "2026", "12", "23")
            os.makedirs(day, exist_ok=True)
            with open(os.path.join(day, "rollout-2026-12-23T00-00-00-%s.jsonl" % thread), "w") as f:
                f.write(json.dumps({"type": "session_meta", "payload": {"id": thread, "cwd": p["cwd"]}}) + "\n")
        emit({"id": rid, "result": {"thread": {"id": thread, "turns": []}, "model": "model-of-the-thread"}})
    elif method == "thread/resume":
        thread = p["threadId"]
        turns = []
        if flag("big") and not p.get("excludeTurns"):
            turns = [{"id": "t-old", "items": [{"type": "agentMessage", "text": "x" * (51 * 1024 * 1024)}]}]
        emit({"id": rid, "result": {"thread": {"id": thread, "turns": turns}, "model": "model-of-the-thread"}})
    elif method == "turn/start":
        refused = os.path.join(here, "refused")
        if flag("limit") and not os.path.exists(refused):
            open(refused, "w").close()
            emit({"id": rid, "error": {"code": -32000, "message": "You've hit your usage limit."}})
            continue
        emit({"id": rid, "result": {"turn": {"id": "turn-1"}}})
        usage = {"inputTokens": 3, "outputTokens": 1, "totalTokens": 4}
        emit({"method": "thread/tokenUsage/updated", "params": {"threadId": thread, "turnId": "turn-1", "tokenUsage": {"total": usage, "last": usage}}})
        emit({"method": "turn/completed", "params": {"threadId": thread, "turn": {"id": "turn-1", "status": "completed"}}})
    else:
        emit({"id": rid, "result": {}})
"#;

const ACCOUNTS: [&str; 2] = ["aaaaaaaa-0000-4000-8000-000000000001", "bbbbbbbb-0000-4000-8000-000000000002"];

struct Fixture {
    _tmp: tempfile::TempDir,
    chat: DeliveryChat,
    events: broadcast::Receiver<Value>,
    cli_dir: PathBuf,
}

async fn fixture(accounts: bool, flags: &[&str]) -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    let server = crate::test_server(tmp.path().join("ppm-home"));
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy()]).unwrap();
    let sid = crate::chat::sessions::insert_session(&db, "demo", "t", true).unwrap().0;
    if accounts {
        for id in ACCOUNTS {
            let home = server.home.join("codex-accounts").join(id);
            std::fs::create_dir_all(&home).unwrap();
            let record = json!({"id":id,"label":id,"type":"chatgpt","home":home,"status":"active","dailyGuardEnabled":false});
            db.execute("INSERT INTO managed_accounts(provider,id,metadata,credentials) VALUES('codex',?,?,'')", rusqlite::params![id, record.to_string()]).unwrap();
            server.account_codex.set_quota(id, json!({"sevenDay":0.1,"weekly":{"utilization":0.1,"resetsAt":"2099-01-07T00:00:00.000Z","windowHours":168.0},"activeAccountId":id}));
        }
        // A refused account is replaced only by one the project approved as a fallback (`codex_fallback::allowed`).
        let approved = json!({"codexFallbackAccounts": ACCOUNTS}).to_string();
        db.execute("INSERT INTO project_settings(name,extra) VALUES('demo',?1)", [approved]).unwrap();
    }
    let cli_dir = tmp.path().join("cli");
    std::fs::create_dir_all(&cli_dir).unwrap();
    for flag in flags {
        std::fs::write(cli_dir.join(flag), "").unwrap();
    }
    let cli = cli_dir.join("fake-cli.py");
    crate::test_fakes::write_fake(&cli, FAKE_CODEX);
    set_test_cli(&proj, cli.as_os_str());
    let chat = open_for_delivery_provider(server.clone(), "demo".into(), sid, "codex").await.unwrap();
    let events = chat.events();
    Fixture { _tmp: tmp, chat, events, cli_dir }
}

impl Fixture {
    fn requests(&self, method: &str) -> Vec<Value> {
        std::fs::read_to_string(self.cli_dir.join("requests.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .filter(|r| r["method"] == method)
            .collect()
    }

    /// Sends one message and reads the chat's events up to its `done`, which must carry no error.
    async fn turn(&mut self, client: &str) -> Vec<Value> {
        self.chat
            .submit(json!({"type":"message","content":client,"permissionMode":"bypassPermissions","clientMessageId":client,"_fromUserSocket":true}))
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        let mut seen: Vec<Value> = Vec::new();
        loop {
            let ev = tokio::time::timeout_at(deadline, self.events.recv())
                .await
                .unwrap_or_else(|_| panic!("no done: {seen:?}"))
                .expect("events");
            assert_ne!(ev["type"], "error", "{ev}; before it {seen:?}");
            let done = ev["type"] == "done";
            seen.push(ev);
            if done {
                return seen;
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_long_codex_thread_is_resumed_without_its_history() {
    let mut f = fixture(false, &["big"]).await;
    f.turn("c-1").await;
    let second = f.turn("c-2").await;
    assert!(f.requests("thread/start")[0]["params"].get("excludeTurns").is_none(), "a new thread has no history to leave out");
    assert_eq!(f.requests("thread/resume")[0]["params"]["excludeTurns"], true);
    assert_eq!(f.requests("turn/start").len(), 2);
    // The turn's model still comes from the resume's answer.
    assert!(second.iter().any(|e| e.to_string().contains("model-of-the-thread")), "{second:?}");
}

/// The first turn opens with `thread/start`, so its params hold no `excludeTurns` for the replay to inherit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_codex_chat_moved_to_another_account_resumes_without_its_history() {
    let mut f = fixture(true, &["limit"]).await;
    f.turn("c-1").await;
    let resumed = f.requests("thread/resume");
    assert_eq!(resumed.len(), 1, "{resumed:?}");
    assert_eq!(resumed[0]["params"]["excludeTurns"], true);
    assert!(f.requests("thread/start")[0]["params"].get("excludeTurns").is_none());
    assert_ne!(resumed[0]["home"], f.requests("thread/start")[0]["home"], "resumed on the other account");
}
