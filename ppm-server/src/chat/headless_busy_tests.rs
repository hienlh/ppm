//! ppm/43 (G14, G16): an extension's or REST message is refused at once (409) when the next turn behind a running one
//! already belongs to someone else (`BUSY_QUEUED`), or when it asks for other picks than the live Claude CLI was started
//! with (`BUSY_DIFFERENT_MODEL` while a turn runs, `BUSY_BACKGROUND_WORK` while a background task lives in it). Driven
//! through the real chat actor with a fake CLI.

use super::socket::{open_for_delivery, set_test_cli, DeliveryChat};
use crate::Server;
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

/// A CLI that stays up across turns. A prompt naming `HOLD:<tag>` or `BG:<tag>` writes `open-<tag>` and answers only once
/// `release-<tag>` exists; a `BG:` turn starts a background task first, which ends (and the CLI's own follow-up turn
/// runs) once `bg-release-<tag>` exists. Every other prompt is answered at once. While `init-hold` exists, the CLI answers
/// its `initialize` only once `init-go` does. No wait outlives 60 s.
const FAKE_CLI: &str = r#"#!/usr/bin/env python3
import json, os, re, sys, time
here = os.path.dirname(os.path.abspath(__file__))

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def read():
    line = sys.stdin.readline()
    if not line:
        sys.exit(0)
    return json.loads(line)

def ack(m):
    send({"type": "control_response", "response": {"subtype": "success", "request_id": m["request_id"], "response": {}}})

def wait_file(name):
    end = time.time() + 60
    while not os.path.exists(os.path.join(here, name)):
        if time.time() > end:
            sys.exit(1)
        time.sleep(0.02)

def answer(sid, n, text):
    send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "a-%d" % n,
          "message": {"id": "m-%d" % n, "role": "assistant", "content": [{"type": "text", "text": text}]}})
    send({"type": "result", "subtype": "success", "session_id": sid, "is_error": False, "result": text})

first = read()
if os.path.exists(os.path.join(here, "init-hold")):
    wait_file("init-go")
ack(first)
n = 0
while True:
    m = read()
    if m.get("type") == "control_request":
        ack(m)
        continue
    if m.get("type") != "user":
        continue
    sid = m["session_id"]
    n += 1
    hold = re.search(r"(HOLD|BG):(\w+)", json.dumps(m))
    if hold:
        open(os.path.join(here, "open-" + hold.group(2)), "w").close()
        wait_file("release-" + hold.group(2))
    if hold and hold.group(1) == "BG":
        send({"type": "system", "subtype": "task_started", "session_id": sid, "task_id": "bg-" + hold.group(2), "status": "running"})
    answer(sid, n, "answer %d" % n)
    if hold and hold.group(1) == "BG":
        wait_file("bg-release-" + hold.group(2))
        send({"type": "system", "subtype": "task_notification", "session_id": sid, "task_id": "bg-" + hold.group(2), "status": "completed"})
        n += 1
        answer(sid, n, "followup %d" % n)
"#;

struct Setup {
    _tmp: tempfile::TempDir,
    server: Server,
    proj: PathBuf,
    cli_dir: PathBuf,
}

fn setup() -> Setup {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    let server = crate::test_server(tmp.path().join("ppm-home"));
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy()]).unwrap();
    let cli_dir = tmp.path().join("cli");
    std::fs::create_dir_all(&cli_dir).unwrap();
    let cli = cli_dir.join("fake-claude.py");
    std::fs::write(&cli, FAKE_CLI).unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    set_test_cli(&proj, cli.as_os_str());
    Setup { _tmp: tmp, server, proj, cli_dir }
}

impl Setup {
    fn new_chat(&self) -> String {
        let db = crate::storage::open_known(&self.server.home, Some(self.server.db_id)).unwrap();
        crate::chat::sessions::insert_session(&db, "demo", "t", false).unwrap().0
    }
    async fn wait_file(&self, name: &str) {
        let path = self.cli_dir.join(name);
        for _ in 0..1000 {
            if path.exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("{name} never appeared");
    }
    fn touch(&self, name: &str) {
        std::fs::write(self.cli_dir.join(name), "1").unwrap();
    }
    async fn rest(&self, sid: &str, body: Value) -> Result<bool, String> {
        super::send_rest(self.server.clone(), "demo".into(), sid.into(), "claude", body)
            .await
            .map_err(|e| format!("{} {}", e.0.as_u16(), e.1))
    }
    fn picks(&self, sid: &str) -> (Option<String>, Option<String>) {
        let db = crate::storage::open_known(&self.server.home, Some(self.server.db_id)).unwrap();
        crate::chat::session_picks::stored(&db, sid).unwrap()
    }
}

fn person(chat: &DeliveryChat, content: &str, extra: Value) {
    let mut msg = json!({"type":"message","content":content,"_fromUserSocket":true,"clientMessageId":uuid::Uuid::new_v4().to_string()});
    for (k, v) in extra.as_object().unwrap() {
        msg[k] = v.clone();
    }
    chat.submit(msg).unwrap();
}

/// Waits for `count` `done` events on `events`.
async fn dones(events: &mut tokio::sync::broadcast::Receiver<Value>, count: usize) {
    let mut seen = 0;
    while seen < count {
        let ev = tokio::time::timeout(Duration::from_secs(20), events.recv()).await.expect("event").expect("recv");
        if ev["type"] == "done" {
            seen += 1;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rest_message_behind_a_next_turn_someone_else_holds_is_refused() {
    let st = setup();

    // The suite's case: a person's `later` message holds the next turn; a REST message after it is refused.
    let sid = st.new_chat();
    let chat = open_for_delivery(st.server.clone(), "demo".into(), sid.clone()).await.unwrap();
    let mut events = chat.events();
    person(&chat, "HOLD:a", json!({}));
    st.wait_file("open-a").await;
    person(&chat, "person later", json!({"priority":"later"}));
    assert_eq!(st.rest(&sid, json!({"content":"rest","priority":"later"})).await, Err("409 BUSY_QUEUED".into()));
    st.touch("release-a");
    dones(&mut events, 2).await;

    // A first REST message behind a person's turn waits for it; a second one would join a turn set up for the first.
    let sid = st.new_chat();
    let chat = open_for_delivery(st.server.clone(), "demo".into(), sid.clone()).await.unwrap();
    let mut events = chat.events();
    person(&chat, "HOLD:b", json!({}));
    st.wait_file("open-b").await;
    assert_eq!(st.rest(&sid, json!({"content":"rest one"})).await, Ok(true));
    assert_eq!(st.rest(&sid, json!({"content":"rest two"})).await, Err("409 BUSY_QUEUED".into()));
    // A person may still queue behind it, and the next turn is theirs: a REST message is refused again.
    person(&chat, "person after rest", json!({}));
    assert_eq!(st.rest(&sid, json!({"content":"rest three"})).await, Err("409 BUSY_QUEUED".into()));
    st.touch("release-b");
    dones(&mut events, 2).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_extension_message_behind_a_next_turn_someone_else_holds_is_refused() {
    let st = setup();
    let sid = st.new_chat();
    {
        let db = crate::storage::open_known(&st.server.home, Some(st.server.db_id)).unwrap();
        db.execute("INSERT INTO extension_sessions(id,owner,bindable,binding) VALUES(?1,'ext.a',0,'{}')", [&sid]).unwrap();
    }
    let chat = open_for_delivery(st.server.clone(), "demo".into(), sid.clone()).await.unwrap();
    let mut events = chat.events();
    person(&chat, "HOLD:e", json!({}));
    st.wait_file("open-e").await;
    person(&chat, "person later", json!({"priority":"later"}));
    let sent = super::send(st.server.clone(), &json!({"extensionId":"ext.a","sessionId":sid,"content":"ext"})).await;
    assert_eq!(sent.map_err(|e| e.to_string()), Err("BUSY_QUEUED".into()));
    st.touch("release-e");
    dones(&mut events, 2).await;
}

/// ppm/47 review (b): PPM's KillShell instruction behind a running turn (`_noEcho`) is no one's next turn: TS pushes it into
/// the CLI past its turn-origin bookkeeping, so a REST message behind it is let in rather than refused as `BUSY_QUEUED`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_kill_shell_instruction_behind_a_turn_holds_no_next_turn() {
    let st = setup();
    let sid = st.new_chat();
    let chat = open_for_delivery(st.server.clone(), "demo".into(), sid.clone()).await.unwrap();
    let mut events = chat.events();
    person(&chat, "HOLD:k", json!({}));
    st.wait_file("open-k").await;
    chat.submit(super::socket::kill_shell_turn("sh-1")).unwrap();
    assert_eq!(st.rest(&sid, json!({"content":"rest behind the instruction"})).await, Ok(true));
    st.touch("release-k");
    dones(&mut events, 1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rest_message_with_its_own_picks_is_refused_while_the_cli_cannot_take_them() {
    let st = setup();
    let sid = st.new_chat();
    let chat = open_for_delivery(st.server.clone(), "demo".into(), sid.clone()).await.unwrap();
    let mut events = chat.events();

    // A turn runs: the CLI keeps the picks it was started with.
    person(&chat, "HOLD:r", json!({}));
    st.wait_file("open-r").await;
    assert_eq!(st.rest(&sid, json!({"content":"low","effort":"low"})).await, Err("409 BUSY_DIFFERENT_MODEL".into()));
    assert_eq!(st.picks(&sid).1, None, "a refused message keeps no pick");
    st.touch("release-r");
    dones(&mut events, 1).await;

    // The turn is over, a background task still runs in the CLI: a new CLI would end it.
    person(&chat, "BG:g", json!({}));
    st.wait_file("open-g").await;
    st.touch("release-g");
    dones(&mut events, 1).await;
    assert_eq!(st.rest(&sid, json!({"content":"low","effort":"low"})).await, Err("409 BUSY_BACKGROUND_WORK".into()));
    assert_eq!(st.picks(&sid).1, None, "a refused message keeps no pick");
    // The same picks as the chat's are no change at all.
    assert!(st.rest(&sid, json!({"content":"same"})).await.is_ok());
    st.touch("bg-release-g");
    dones(&mut events, 2).await;

    // Nothing lives in the CLI any more: the message runs on its picks, and the chat keeps them.
    assert!(st.rest(&sid, json!({"content":"low","effort":"low"})).await.is_ok());
    dones(&mut events, 1).await;
    assert_eq!(st.picks(&sid).1.as_deref(), Some("low"));
    // Now they are the chat's: the same effort behind a running turn is no change, and waits.
    person(&chat, "HOLD:s", json!({}));
    st.wait_file("open-s").await;
    assert_eq!(st.rest(&sid, json!({"content":"low again","effort":"low"})).await, Ok(true));
    st.touch("release-s");
    dones(&mut events, 2).await;
}

/// TS `awaitLiveStreamOrNone`: a server's message waits for a consumer that is still starting at most 30 s, then is refused
/// with `BUSY_STARTING` (503 on REST) and never runs. The Rust actor reads no message while its CLI starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rest_message_the_chat_cannot_take_in_time_is_refused_and_never_runs() {
    let st = setup();
    super::super::socket::set_test_admit_wait(&st.proj, Duration::from_secs(1));
    st.touch("init-hold");
    let sid = st.new_chat();
    let chat = open_for_delivery(st.server.clone(), "demo".into(), sid.clone()).await.unwrap();
    let mut events = chat.events();
    person(&chat, "first", json!({}));
    let sent = tokio::time::timeout(Duration::from_secs(5), st.rest(&sid, json!({"content":"too late"}))).await;
    st.touch("init-go");
    assert_eq!(sent.expect("the sender waits a bounded time"), Err("503 BUSY_STARTING".into()));
    dones(&mut events, 1).await;
    assert!(tokio::time::timeout(Duration::from_secs(2), dones(&mut events, 1)).await.is_err(), "the refused message never runs");
    // Its place was given back: the next one runs.
    assert!(st.rest(&sid, json!({"content":"in time"})).await.is_ok());
    dones(&mut events, 1).await;
}
