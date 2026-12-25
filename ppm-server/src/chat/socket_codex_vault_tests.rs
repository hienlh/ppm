//! ppm/304: a vault value an AI was handed leaves the rollout of a Codex chat once the turn is over, whichever account's home
//! the rollout is in, and never while Codex writes to it. Codex keeps its rollout open: replaced under a live app-server, the
//! file loses every later turn of that app-server (measured on codex 0.177.3).

use super::*;
use std::path::Path;
use std::time::Duration;

const THREAD: &str = "33333333-3333-4333-8333-333333333333";
const SECRET: &str = "made-up-horse-battery-91";

/// Appends to the rollout named in `where` through one handle it opens with the thread, as Codex does. `SILENT` keeps the turn
/// open for 6 s without a word in the file, then answers; `DIES` ends the process in the middle of the turn; `LINGERS` keeps it
/// alive for 5 s after its input is closed, and then writes once more.
const FAKE_CODEX: &str = r#"#!/usr/bin/env python3
import json, os, sys, time, uuid
here = os.path.dirname(os.path.abspath(__file__))
if "--version" in sys.argv:
    print("codex-cli 0.177.3-fake")
    sys.exit(0)
rollout = None
lingers = False
def emit(o):
    print(json.dumps(o), flush=True)
def record(kind, **extra):
    rollout.write(json.dumps({"type": "event_msg", "payload": dict(type=kind, **extra)}) + "\n")
    rollout.flush()
for line in sys.stdin:
    req = json.loads(line)
    if "method" not in req or "id" not in req:
        continue
    rid, method, p = req["id"], req["method"], req.get("params") or {}
    if method == "initialize":
        emit({"id": rid, "result": {"userAgent": "fake", "platformFamily": "unix", "platformOs": "linux"}})
    elif method in ("thread/start", "thread/resume"):
        thread = open(os.path.join(here, "thread")).read()
        path = open(os.path.join(here, "where")).read()
        rollout = open(path, "a")
        emit({"id": rid, "result": {"thread": {"id": thread, "turns": [], "cwd": p.get("cwd"), "path": path}, "model": "fake", "reasoningEffort": "low"}})
    elif method == "turn/start":
        turn = str(uuid.uuid4())
        text = "\n".join(i.get("text", "") for i in p.get("input", []) if i.get("type") == "text").split("</ppm-shared-context>")[-1].strip()
        emit({"id": rid, "result": {"turn": {"id": turn, "status": "inProgress", "items": []}}})
        emit({"method": "turn/started", "params": {"threadId": thread, "turn": {"id": turn, "status": "inProgress", "items": []}}})
        record("task_started", turn_id=turn)
        if "SILENT" in text:
            time.sleep(6)
        lingers = lingers or "LINGERS" in text
        record("agent_message", message="answer to " + text)
        if "DIES" in text:
            sys.exit(1)
        record("task_complete", turn_id=turn)
        emit({"method": "turn/completed", "params": {"threadId": thread, "turn": {"id": turn, "status": "completed", "items": [], "error": None}}})
    elif method == "account/read":
        emit({"id": rid, "result": {"account": {"type": "apiKey"}, "requiresOpenaiAuth": False}})
    else:
        emit({"id": rid, "result": {}})
if lingers:
    time.sleep(5)
    record("agent_message", message="last words")
"#;

/// A chat of `provider` on the stand-in CLI `script` (rr's `live_mode_tests` fixture, which this branch does not have).
struct Fixture {
    _tmp: tempfile::TempDir,
    server: Server,
    sid: String,
    chat: DeliveryChat,
    events: broadcast::Receiver<Value>,
    cli_dir: PathBuf,
}

async fn fixture_with(provider: &str, script: &str) -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    let server = crate::test_server(tmp.path().join("ppm-home"));
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy()]).unwrap();
    let sid = crate::chat::sessions::insert_session(&db, "demo", "t", provider == "codex").unwrap().0;
    let cli_dir = tmp.path().join("cli");
    std::fs::create_dir_all(&cli_dir).unwrap();
    let cli = cli_dir.join("fake-cli.py");
    crate::test_fakes::write_fake(&cli, script);
    set_test_cli(&proj, cli.as_os_str());
    let chat = open_for_delivery_provider(server.clone(), "demo".into(), sid.clone(), provider).await.unwrap();
    let events = chat.events();
    Fixture { _tmp: tmp, server, sid, chat, events, cli_dir }
}

impl Fixture {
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
    fn send(&self, content: &str, mode: &str, client: &str) {
        self.chat
            .submit(json!({"type":"message","content":content,"permissionMode":mode,"clientMessageId":client,"_fromUserSocket":true}))
            .unwrap();
    }
}

/// A Codex chat whose rollout is in the home of the managed account `acct1`; its AI was handed [`SECRET`].
async fn chat() -> (Fixture, PathBuf) {
    let f = fixture_with("codex", FAKE_CODEX).await;
    let rollout = put(&f, "acct1", THREAD, "");
    std::fs::write(f.cli_dir.join("thread"), THREAD).unwrap();
    std::fs::write(f.cli_dir.join("where"), rollout.to_str().unwrap()).unwrap();
    f.server.vault.redactor.note(&f.sid, &[("Mail".into(), SECRET.into())]);
    (f, rollout)
}

fn put(f: &Fixture, account: &str, thread: &str, text: &str) -> PathBuf {
    let dir = f.server.home.join("codex-accounts").join(account).join("sessions/2026/12/24");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("rollout-2026-12-24T01-02-03-{thread}.jsonl"));
    std::fs::write(&file, format!("{}\n{text}", json!({"type": "session_meta", "payload": {"id": thread}}))).unwrap();
    file
}

fn read(file: &Path) -> String {
    std::fs::read_to_string(file).unwrap()
}

async fn until_hidden(file: &Path) {
    for _ in 0..300 {
        if read(file).contains("[vault:Mail]") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let text = read(file);
    assert!(!text.contains(SECRET) && text.contains("[vault:Mail]"), "{}: {text}", file.display());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_vault_value_leaves_every_accounts_copy_of_a_codex_chat_and_no_other_chat() {
    let (mut f, rollout) = chat().await;
    let said = format!("{}\n", json!({"type": "event_msg", "payload": {"type": "agent_message", "message": format!("it is {SECRET}")}}));
    // The chat ran on another account before; another chat's file holds the same words.
    let earlier = put(&f, "acct2", THREAD, &said);
    let other = put(&f, "acct1", "44444444-4444-4444-8444-444444444444", &said);
    f.send(&format!("log in with {SECRET}"), "bypassPermissions", "c-1");
    f.until("done", |e| e["type"] == "done").await;
    until_hidden(&rollout).await;
    until_hidden(&earlier).await;
    assert!(read(&other).contains(SECRET));
    assert!(read(&rollout).contains("answer to log in with [vault:Mail]"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_codex_chats_rollout_is_not_replaced_while_the_next_turn_writes_to_it() {
    use std::os::unix::fs::MetadataExt;
    let (mut f, rollout) = chat().await;
    f.send(&format!("log in with {SECRET}"), "bypassPermissions", "c-1");
    f.until("done", |e| e["type"] == "done").await;
    let inode = std::fs::metadata(&rollout).unwrap().ino();
    // Behind the settle of the first turn's pass, and still for longer than a file must be to count as finished.
    f.send("SILENT", "bypassPermissions", "c-2");
    f.until("done", |e| e["type"] == "done").await;
    assert_eq!(std::fs::metadata(&rollout).unwrap().ino(), inode, "replaced under a live app-server");
    until_hidden(&rollout).await;
    assert!(read(&rollout).contains("answer to SILENT"), "the turn that ran meanwhile is lost: {}", read(&rollout));
}

/// The turn may end long before its app-server does, and may end without a word from it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_vault_value_leaves_the_rollout_of_a_turn_that_failed_or_whose_codex_was_slow_to_go() {
    for (how, kept) in [("DIES", "answer to"), ("LINGERS", "answer to")] {
        let (mut f, rollout) = chat().await;
        f.send(&format!("{how} with {SECRET}"), "bypassPermissions", "c-1");
        f.until("done", |e| e["type"] == "done").await;
        until_hidden(&rollout).await;
        assert!(read(&rollout).contains(kept), "{how}: {}", read(&rollout));
    }
}
