//! ppm/25: a turn PPM runs for itself (`_internalOrigin`: a group member or router, a prompt schedule, the agent proxy)
//! goes through the real chat actor and gets none of what the TS chat socket adds. See `docs/design/sdk-host-turns-b.md`
//! → Tests.

use super::*;
use crate::chat::internal_turn::{self, Origin, Request};
use std::time::Duration;

/// A CLI that stays up across turns. Each user message runs `steps.json` as PreToolUse hooks (request ids suffixed with
/// the turn number), answers with one text and a result. Every start appends its argv to `argv.log`.
const FAKE_CLI: &str = r#"#!/usr/bin/env python3
import json, os, sys, time
here = os.path.dirname(os.path.abspath(__file__))
with open(os.path.join(here, "argv.log"), "a") as f:
    f.write(json.dumps(sys.argv[1:]) + "\n")
with open(os.path.join(here, "env.log"), "a") as f:
    keys = ["CLAUDE_CODE_AUTO_COMPACT_WINDOW", "CLAUDE_CODE_DISABLE_1M_CONTEXT"]
    f.write(json.dumps({k: os.environ.get(k) for k in keys}) + "\n")
out = open(os.path.join(here, "answers.jsonl"), "a")
queue = []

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

def answer_to(rid):
    while True:
        m = read()
        if m.get("type") == "control_response" and m["response"].get("request_id") == rid:
            return m
        if m.get("type") == "control_request":
            ack(m)
        else:
            queue.append(m)

def next_user():
    while True:
        m = queue.pop(0) if queue else read()
        if m.get("type") == "control_request":
            ack(m)
        elif m.get("type") == "user":
            return m

ack(read())
n = 0
while True:
    user = next_user()
    sid = user["session_id"]
    n += 1
    # An account with no long-context access: the API refuses every [1m] request (the CLI's error record for it).
    if os.path.exists(os.path.join(here, "long-context.json")) and any(a.lower().endswith("[1m]") for a in sys.argv[1:]):
        send({"type": "assistant", "error": "rate_limit", "isApiErrorMessage": True, "session_id": sid,
              "message": {"content": [{"type": "text", "text": "Usage credits are required for long context requests."}]}})
        continue
    rejection = os.path.join(here, "reject-first.json")
    if os.path.exists(rejection) and len(open(os.path.join(here, "argv.log")).readlines()) <= json.load(open(rejection)):
        send({"type": "assistant", "error": "rate_limit", "message": {"content": [{"type": "text", "text": "Rate limited"}]}})
        continue
    for step in json.load(open(os.path.join(here, "steps.json"))):
        rid = "%s-%d" % (step["id"], n)
        send({"type": "control_request", "request_id": rid, "request": {"subtype": "hook_callback", "callback_id": "approve-write",
              "input": {"hook_event_name": "PreToolUse", "tool_name": step["tool"], "tool_input": step["input"]}}})
        out.write(json.dumps(answer_to(rid)["response"]) + "\n")
        out.flush()
    send({"type": "stream_event", "session_id": sid, "parent_tool_use_id": None,
          "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "answer %d" % n}}})
    send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "a-%d" % n,
          "message": {"id": "m-%d" % n, "role": "assistant", "content": [{"type": "text", "text": "answer %d" % n}]}})
    followup = os.path.join(here, "followup.json")
    if n == 1 and os.path.exists(followup):
        send({"type": "system", "subtype": "task_started", "session_id": sid, "task_id": "bg-1", "status": "running"})
    send({"type": "result", "subtype": "success", "session_id": sid, "is_error": False, "result": "answer %d" % n})
    if n == 1 and os.path.exists(followup):
        # A background task outlives the turn: its subagent's output (600 events, past the chat's buffer), then its end,
        # on which the CLI carries on by itself with a turn no message opened.
        pause = json.load(open(followup))["pause"]
        for i in range(600):
            send({"type": "stream_event", "session_id": sid, "parent_tool_use_id": "bg-tool",
                  "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "."}}})
        time.sleep(pause)
        send({"type": "system", "subtype": "task_notification", "session_id": sid, "task_id": "bg-1", "status": "completed"})
        send({"type": "stream_event", "session_id": sid, "parent_tool_use_id": None,
              "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "followup"}}})
        send({"type": "result", "subtype": "success", "session_id": sid, "is_error": False, "result": "followup"})
"#;

struct Setup {
    tmp: tempfile::TempDir,
    server: Server,
    proj: PathBuf,
    cli_dir: PathBuf,
}

/// Project `demo` with a remembered rule for `make` and a remembered waiver for reading its `.env`, and the fake CLI
/// serving `demo` and the unregistered folder `loose`.
fn setup(steps: Value) -> Setup {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::create_dir_all(tmp.path().join("loose")).unwrap();
    let server = crate::test_server(tmp.path().join("ppm-home"));
    let p = proj.to_string_lossy().into_owned();
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [&p]).unwrap();
    db.execute(
        "INSERT INTO settings(key,value) VALUES('remembered_approvals',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [json!({"enabled": true}).to_string()],
    )
    .unwrap();
    let key = super::super::remembered_approvals::project_key(&p);
    db.execute(
        "INSERT INTO approval_rules(id,project_key,project_name,kind,pattern,label,created_at,created_via,last_used_at,use_count)
         VALUES('rule-make',?1,'demo','command','make','Run `make`',100,'chat',NULL,0)",
        [&key],
    )
    .unwrap();
    let env = json!({"file_path": format!("{p}/.env")});
    let waiver = super::super::remembered_approvals::approval_pattern_for(&super::super::remembered_approvals::ApprovalRequestShape {
        tool: "Read",
        input: &env,
        project_path: &p,
        hard_limits: &[crate::smart_approval::types::HardLimitCategory::Secrets],
    })
    .expect("a secrets read can be waived");
    db.execute(
        "INSERT INTO approval_rules(id,project_key,project_name,kind,pattern,label,created_at,created_via,last_used_at,use_count)
         VALUES('rule-env',?1,'demo',?2,?3,?4,100,'chat',NULL,0)",
        rusqlite::params![key, waiver.kind, waiver.pattern, waiver.label],
    )
    .unwrap();
    let cli_dir = tmp.path().join("cli");
    std::fs::create_dir_all(&cli_dir).unwrap();
    let cli = cli_dir.join("fake-claude.py");
    crate::test_fakes::write_fake(&cli, &FAKE_CLI);
    std::fs::write(cli_dir.join("steps.json"), steps.to_string()).unwrap();
    set_test_cli(&proj, cli.as_os_str());
    set_test_cli(&tmp.path().join("loose"), cli.as_os_str());
    Setup { tmp, server, proj, cli_dir }
}

fn steps(p: &std::path::Path) -> Value {
    json!([
        {"id":"r-ls","tool":"Bash","input":{"command":"ls -la"}},
        {"id":"r-make","tool":"Bash","input":{"command":"make build"}},
        {"id":"r-env","tool":"Read","input":{"file_path":format!("{}/.env", p.display())}},
        {"id":"r-push","tool":"Bash","input":{"command":"git push origin main"}},
    ])
}

fn new_chat(server: &Server) -> String {
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    crate::chat::sessions::insert_session(&db, "demo", "t", false).unwrap().0
}

fn rule_uses(server: &Server) -> i64 {
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db.query_row("SELECT coalesce(sum(use_count),0) FROM approval_rules", [], |r| r.get(0)).unwrap()
}

fn unread(server: &Server, sid: &str) -> Vec<(String, Option<String>)> {
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    let mut q = db.prepare("SELECT type,project FROM session_unread WHERE session_id=?1").unwrap();
    q.query_map([sid], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
}

/// Answers a card the way the chat's own socket does: claim, then `approval_response` from the user socket.
async fn answer_in_chat(server: &Server, key: &str, request: &str, approved: bool) {
    let handle = server.chats.handle(key).expect("live chat");
    let token = match handle.cards.lock().unwrap().claim(&handle.state.lock().unwrap(), request) {
        ClaimOutcome::Claimed { token, .. } => token,
        _ => panic!("the chat's own socket can claim {request}"),
    };
    handle
        .commands
        .send(json!({"type":"approval_response","requestId":request,"_claimToken":token,"approved":approved,"_fromUserSocket":true,"_answerBy":"ws"}))
        .await
        .unwrap();
}

/// What a door outside the chat answers about one waiting card.
struct Seen {
    live_card: bool,
    live_card_state: bool,
    card_place: bool,
    attention: bool,
    status: bool,
    running: bool,
    live: LiveChat,
}

fn seen(server: &Server, project: &str, sid: &str) -> Seen {
    Seen {
        live_card: server.chats.live_card(sid).is_some(),
        live_card_state: server.chats.live_card_state(sid).is_some(),
        card_place: server.chats.card_place(sid).is_some(),
        attention: server.chats.list_live().iter().any(|l| l.session_id == sid),
        status: server.chats.list_live_status().contains_key(sid),
        running: server.chats.running(None).iter().any(|r| r["sessionId"] == sid),
        live: server.chats.live(project, sid).expect("live chat"),
    }
}

fn lifecycle_names(rx: &mut broadcast::Receiver<crate::assistant::telegram::ports::Lifecycle>, sid: &str) -> Vec<String> {
    let mut out = Vec::new();
    while let Ok(l) = rx.try_recv() {
        let shown = format!("{l:?}");
        if shown.contains(sid) {
            out.push(shown.split([' ', '{']).next().unwrap_or("").to_owned());
        }
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn internal_turns_get_none_of_the_sockets_extras_and_a_persons_turn_gets_them_back() {
    let _ports = crate::assistant::telegram::inbound::tests::PORTS_LOCK.lock().await;
    let st = setup(json!([]));
    std::fs::write(st.cli_dir.join("steps.json"), steps(&st.proj).to_string()).unwrap();
    let server = st.server.clone();
    crate::assistant::chat_control::install(server.clone());
    let mut lifecycle = crate::assistant::telegram::ports::get().unwrap().lifecycle.subscribe();

    let mut last = String::new();
    for origin in [Origin::GroupChat, Origin::Scheduler, Origin::Proxy] {
        let sid = new_chat(&server);
        let key = format!("demo/{sid}");
        let chat = open_for_delivery(server.clone(), "demo".into(), sid.clone()).await.unwrap();
        let mut events = chat.events();
        let mut request = Request::new("go", origin);
        request.mode = Some("default".into());
        let turn = tokio::spawn({
            let chat = chat.clone();
            async move { internal_turn::run(&chat, &request, Duration::from_secs(60), |_| {}, std::future::pending()).await }
        });
        let (mut cards, mut auto) = (Vec::new(), Vec::new());
        loop {
            let ev = tokio::time::timeout(Duration::from_secs(20), events.recv()).await.expect("event").expect("recv");
            match ev["type"].as_str() {
                Some("approval_request") => {
                    let req = ev["requestId"].as_str().unwrap().to_owned();
                    // Stored on the chat, offering nothing to remember.
                    assert_eq!(chat.state()["pendingApproval"]["requestId"], req.as_str(), "{origin:?}");
                    assert!(ev.get("remember").is_none() && ev.get("rule").is_none(), "{origin:?}: {ev}");
                    // Nothing outside the chat sees it.
                    let s = seen(&server, "demo", &sid);
                    assert!(!s.live_card && !s.live_card_state && !s.card_place && !s.attention && !s.status && !s.running, "{origin:?}");
                    assert!(!s.live.running && !s.live.card, "{origin:?}: the dispatcher reads an idle chat");
                    // And nothing outside the chat can answer it.
                    for by in ["telegram", "assistant_card"] {
                        let got = crate::assistant::chat_control::answer_approval_on_server(&server, &sid, &req, &json!({"approved": true}), by).await;
                        assert_eq!(got.as_deref(), Some("stale"), "{origin:?} {by}");
                    }
                    assert_eq!(server.chats.answer_approval(&server, &sid, &req, &json!({"approved": true}), "assistant").await.as_deref(), Some("stale"));
                    let tool = crate::assistant::hub_tools::call_answer_approval(
                        &server,
                        "caller",
                        json!({"project":"demo","sessionId":sid,"requestId":req,"decision":"allow"}),
                    )
                    .await;
                    assert!(tool.is_err(), "{origin:?}: chat_answer_approval refuses it");
                    answer_in_chat(&server, &key, &req, true).await;
                    cards.push(req);
                }
                Some("auto_approved") => auto.push(ev),
                Some("done") => break,
                _ => {}
            }
        }
        let outcome = turn.await.unwrap();
        assert!(outcome.ok, "{origin:?}: {outcome:?}");
        assert_eq!(outcome.text, "answer 1");
        // No Smart read pass, no remembered rule, no waiver: every step asked.
        assert_eq!(cards, ["r-ls-1", "r-make-1", "r-env-1", "r-push-1"], "{origin:?}");
        assert!(auto.is_empty(), "{origin:?}: {auto:?}");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(rule_uses(&server), 0, "{origin:?}: no remembered rule or waiver touched");
        assert!(unread(&server, &sid).is_empty(), "{origin:?}: no approval or Chat completed notification");
        assert!(lifecycle_names(&mut lifecycle, &sid).is_empty(), "{origin:?}: no Lifecycle event");
        last = sid;
    }

    // A person's message into the same chat gets all of it back.
    let key = format!("demo/{last}");
    let chat = open_for_delivery(server.clone(), "demo".into(), last.clone()).await.unwrap();
    let mut events = chat.events();
    chat.submit(json!({"type":"message","content":"go","permissionMode":"default","clientMessageId":"person-1","_fromUserSocket":true})).unwrap();
    let (mut cards, mut auto) = (Vec::new(), Vec::new());
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(20), events.recv()).await.expect("event").expect("recv");
        match ev["type"].as_str() {
            Some("approval_request") => {
                let req = ev["requestId"].as_str().unwrap().to_owned();
                let s = seen(&server, "demo", &last);
                assert!(s.live_card && s.live_card_state && s.card_place && s.attention && s.status && s.running);
                assert!(s.live.running && s.live.card);
                answer_in_chat(&server, &key, &req, true).await;
                cards.push(req);
            }
            Some("auto_approved") => auto.push(ev["requestId"].as_str().unwrap().to_owned()),
            Some("done") => break,
            _ => {}
        }
    }
    assert_eq!(cards, ["r-push-2"], "Smart runs the read, the rule and the waiver answer the rest");
    assert_eq!(auto, ["r-make-2", "r-env-2"], "the chat's second turn");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(rule_uses(&server), 2);
    let kinds: Vec<String> = unread(&server, &last).into_iter().map(|(t, _)| t).collect();
    assert!(!kinds.is_empty(), "a person's turn notifies: {kinds:?}");
    let names = lifecycle_names(&mut lifecycle, &last);
    assert!(names.iter().any(|n| n == "UserMessage") && names.iter().any(|n| n == "TurnEnded"), "{names:?}");
    drop(st.tmp);
}

/// The dispatcher sends a session schedule into a chat whose running turn is PPM's own, and the actor queues it behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_schedule_firing_during_an_internal_turn_is_sent_and_queued_behind_it() {
    let st = setup(json!([]));
    std::fs::write(st.cli_dir.join("steps.json"), json!([{"id":"r-push","tool":"Bash","input":{"command":"git push"}}]).to_string()).unwrap();
    let server = st.server.clone();
    let sid = new_chat(&server);
    let key = format!("demo/{sid}");
    let chat = open_for_delivery(server.clone(), "demo".into(), sid.clone()).await.unwrap();
    let mut events = chat.events();
    let mut request = Request::new("group turn", Origin::GroupChat);
    request.mode = Some("default".into());
    let turn = tokio::spawn({
        let chat = chat.clone();
        async move { internal_turn::run(&chat, &request, Duration::from_secs(60), |_| {}, std::future::pending()).await }
    });
    let mut order = Vec::new();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(20), events.recv()).await.expect("event").expect("recv");
        match ev["type"].as_str() {
            Some("approval_request") => {
                let req = ev["requestId"].as_str().unwrap().to_owned();
                if req == "r-push-1" {
                    // What `schedules::dispatch::pump` reads: the chat is idle, so it sends.
                    let live = chat.live();
                    assert!(!live.running && !live.card);
                    assert!(server.chats.live("demo", &sid).is_some_and(|l| !l.running && !l.card));
                    let queued = chat
                        .submit(json!({"type":"message","clientMessageId":"schedule-1","content":"scheduled","origin":"schedule"}))
                        .unwrap();
                    assert!(queued, "the actor holds it behind the running turn");
                }
                answer_in_chat(&server, &key, &req, true).await;
            }
            Some("turn_started") => order.push(ev["clientMessageId"].as_str().unwrap_or("").to_owned()),
            Some("done") => {
                order.push("done".into());
                if order.iter().filter(|o| *o == "done").count() == 2 {
                    break;
                }
            }
            _ => {}
        }
    }
    let first = turn.await.unwrap();
    assert!(first.ok, "{first:?}");
    assert_eq!(order.len(), 4, "{order:?}");
    assert_eq!(order[1], "done");
    assert_eq!(order[2], "schedule-1", "the schedule's turn starts after the internal one ended: {order:?}");
}

/// A kept CLI takes an internal message as it is: `maxTurns` and `oneMContext` shape only a CLI the message opens.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_warm_cli_takes_a_schedule_message_without_restarting() {
    let st = setup(json!([]));
    let server = st.server.clone();
    let sid = new_chat(&server);
    let chat = open_for_delivery(server.clone(), "demo".into(), sid.clone()).await.unwrap();
    let mut events = chat.events();
    chat.submit(json!({"type":"message","content":"hi","permissionMode":"default","clientMessageId":"person-1","_fromUserSocket":true})).unwrap();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(20), events.recv()).await.expect("event").expect("recv");
        if ev["type"] == "done" {
            break;
        }
    }
    let mut request = Request::new("scheduled", Origin::Scheduler);
    request.mode = Some("default".into());
    request.max_turns = Some(3);
    request.one_m_context = Some(false);
    let outcome = internal_turn::run(&chat, &request, Duration::from_secs(30), |_| {}, std::future::pending()).await;
    assert!(outcome.ok, "{outcome:?}");
    assert_eq!(outcome.text, "answer 2", "the same CLI answered its second message");
    let starts = std::fs::read_to_string(st.cli_dir.join("argv.log")).unwrap();
    assert_eq!(starts.lines().count(), 1, "one CLI for both turns");
}

/// A `[1m]` turn on an account with no long-context access goes again once, on the same account, without 1M: no cooldown,
/// no switch, one plain line in the chat, and the account is kept off 1M for its next turns.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_long_context_refusal_runs_the_turn_again_without_1m_on_the_same_account() {
    let st = setup(json!([]));
    std::fs::write(st.cli_dir.join("long-context.json"), "{}").unwrap();
    let server = st.server.clone();
    let account = "acct-no-long-context";
    crate::accounts::seed_claude_account(&server, account, "sk-ant-oat01-long-context-test");
    let sid = new_chat(&server);
    let chat = open_for_delivery(server.clone(), "demo".into(), sid.clone()).await.unwrap();
    let mut events = chat.events();
    chat.submit(json!({"type":"message","content":"hi","permissionMode":"default","clientMessageId":"person-1","_fromUserSocket":true})).unwrap();
    let (mut lines, mut answer) = (Vec::new(), String::new());
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(20), events.recv()).await.expect("event").expect("recv");
        match ev["type"].as_str() {
            Some("account_retry") => lines.push(ev["reason"].as_str().unwrap_or("").to_owned()),
            Some("error") => panic!("the turn ended in an error: {ev}"),
            Some("text") => answer.push_str(ev["content"].as_str().unwrap_or("")),
            Some("done") => break,
            _ => {}
        }
    }
    assert_eq!(lines, [crate::accounts::retry::LONG_CONTEXT_FALLBACK], "one plain line");
    assert_eq!(answer, "answer 1");
    let starts: Vec<Value> = std::fs::read_to_string(st.cli_dir.join("argv.log")).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let model = |argv: &Value| {
        let a = argv.as_array().unwrap();
        a[a.iter().position(|x| x == "--model").unwrap() + 1].as_str().unwrap().to_owned()
    };
    assert_eq!(starts.iter().map(model).collect::<Vec<_>>(), ["claude-opus-5-6[1m]", "claude-opus-5-6"], "1M on by default, then once without");
    assert!(crate::accounts::retry::no_long_context(account), "kept off 1M for its next turns");
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    let record = crate::accounts::store::account(&db, "claude", account).unwrap().unwrap();
    assert!(record["cooldownUntil"].is_null(), "not cooled down as a rate limit: {record}");
}

/// Each CLI start's `--model`, in order.
fn started_models(st: &Setup) -> Vec<String> {
    std::fs::read_to_string(st.cli_dir.join("argv.log")).unwrap_or_default().lines().map(|l| {
        let a: Vec<String> = serde_json::from_str(l).unwrap();
        a[a.iter().position(|x| x == "--model").unwrap() + 1].clone()
    }).collect()
}

/// Each CLI start's window environment, in order.
fn started_windows(st: &Setup) -> Vec<Value> {
    std::fs::read_to_string(st.cli_dir.join("env.log")).unwrap_or_default().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

/// Sends a person's message and waits for its turn to end; panics on an error frame. Answers the turn's `done`.
async fn person_turn(chat: &DeliveryChat, events: &mut broadcast::Receiver<Value>, id: &str) -> Value {
    chat.submit(json!({"type":"message","content":"hi","permissionMode":"default","clientMessageId":id,"_fromUserSocket":true})).unwrap();
    // Only the `done` after this message's own `turn_started` is its result: an earlier turn's events may still be queued.
    let mut started = false;
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(20), events.recv()).await.expect("event").expect("recv");
        match ev["type"].as_str() {
            Some("turn_started") if ev["clientMessageId"] == id => started = true,
            Some("error") if started => panic!("the turn ended in an error: {ev}"),
            Some("done") if started => return ev,
            _ => {}
        }
    }
}

fn set_ai(server: &Server, ai: Value) {
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('ai',?1)", [ai.to_string()]).unwrap();
}

/// A CLI an internal message opens with 1M off (a group-chat turn) is parked as what it is, held to 200K: another such
/// message still goes into it, but the chat's next 1M turn starts a CLI of its own instead of running in that one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cli_opened_without_1m_is_never_taken_for_a_1m_turn() {
    let st = setup(json!([]));
    let server = st.server.clone();
    let sid = new_chat(&server);
    let chat = open_for_delivery(server.clone(), "demo".into(), sid.clone()).await.unwrap();
    for _ in 0..2 {
        let mut request = Request::new("member turn", Origin::Scheduler);
        request.mode = Some("default".into());
        request.one_m_context = Some(false);
        let outcome = internal_turn::run(&chat, &request, Duration::from_secs(30), |_| {}, std::future::pending()).await;
        assert!(outcome.ok, "{outcome:?}");
    }
    assert_eq!(started_models(&st), ["claude-opus-5-6"], "two 1M-off messages, one CLI");
    let mut events = chat.events();
    let done = person_turn(&chat, &mut events, "person-1").await;
    assert_eq!(started_models(&st), ["claude-opus-5-6", "claude-opus-5-6[1m]"], "the 1M turn got its own CLI; its done: {done}");
    let windows = started_windows(&st);
    assert_eq!(windows[0], json!({"CLAUDE_CODE_AUTO_COMPACT_WINDOW": "200000", "CLAUDE_CODE_DISABLE_1M_CONTEXT": "1"}));
    assert_eq!(windows[1], json!({"CLAUDE_CODE_AUTO_COMPACT_WINDOW": null, "CLAUDE_CODE_DISABLE_1M_CONTEXT": null}));
}

/// Turning the 1M switch off between two turns closes the kept 1M CLI; the next turn starts held to 200K.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn turning_1m_off_restarts_the_kept_cli_in_200k() {
    let st = setup(json!([]));
    let server = st.server.clone();
    let sid = new_chat(&server);
    let chat = open_for_delivery(server.clone(), "demo".into(), sid.clone()).await.unwrap();
    let mut events = chat.events();
    person_turn(&chat, &mut events, "person-1").await;
    set_ai(&server, json!({"providers": {"claude": {"context_1m": false}}}));
    person_turn(&chat, &mut events, "person-2").await;
    assert_eq!(started_models(&st), ["claude-opus-5-6[1m]", "claude-opus-5-6"]);
    assert_eq!(started_windows(&st)[1], json!({"CLAUDE_CODE_AUTO_COMPACT_WINDOW": "200000", "CLAUDE_CODE_DISABLE_1M_CONTEXT": "1"}));
}

/// A spare started with 1M on is not taken by a new chat's first turn once the switch is off: that turn starts its own CLI.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_spare_started_under_the_other_1m_setting_is_not_adopted() {
    let st = setup(json!([]));
    let server = st.server.clone();
    super::super::claude_spare::prewarm(server.clone(), "demo".into(), st.proj.clone(), json!({"permissionMode": "default"})).await;
    for _ in 0..100 {
        if !started_models(&st).is_empty() { break }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(started_models(&st), ["claude-opus-5-6[1m]"], "the spare runs with 1M on");
    set_ai(&server, json!({"providers": {"claude": {"context_1m": false}}}));
    let sid = new_chat(&server);
    let chat = open_for_delivery(server.clone(), "demo".into(), sid.clone()).await.unwrap();
    let mut events = chat.events();
    person_turn(&chat, &mut events, "person-1").await;
    assert_eq!(started_models(&st), ["claude-opus-5-6[1m]", "claude-opus-5-6"], "the turn started its own CLI");
}

/// A cap changes the login fingerprint, closing the warm CLI as options_changed.
/// Both deliveries must leave the queue and run on the account with room.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn capped_warm_cli_options_changed_dispatches_queued_messages() {
    for max_retry in [0, 3] {
        let st = setup(json!([]));
        let server = st.server.clone();
        crate::accounts::seed_claude_account(&server, "jim", "sk-ant-oat-test-jim");
        crate::accounts::seed_claude_account(&server, "alden", "sk-ant-oat-test-alden");
        crate::accounts::seed_claude_usage(&server, "jim", 0.1, 0.1);
        crate::accounts::seed_claude_usage(&server, "alden", 0.1, 0.95);
        let sid = new_chat(&server);
        {
            let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
            crate::accounts::bind(&db, &sid, "claude", "jim").unwrap();
            crate::basic::settings_store::put(&db, "account_max_retry", &json!(max_retry)).unwrap();
        }
        let chat = open_for_delivery(server.clone(), "demo".into(), sid.clone()).await.unwrap();
        let mut events = chat.events();
        chat.submit(json!({"type":"message","content":"warm","permissionMode":"default","clientMessageId":"warm","_fromUserSocket":true})).unwrap();
        loop {
            let ev = tokio::time::timeout(Duration::from_secs(20), events.recv()).await.unwrap().unwrap();
            if ev["type"] == "done" { break; }
        }
        crate::accounts::seed_claude_usage(&server, "jim", 0.1, 0.95);
        {
            let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
            let mut a = crate::accounts::store::account(&db, "claude", "jim").unwrap().unwrap();
            a["usageCaps"] = json!({"weekly":95});
            crate::accounts::store::update(&db, "claude", &a).unwrap();
        }
        for id in ["queued-1", "queued-2"] {
            chat.submit(json!({"type":"message","content":id,"permissionMode":"default","clientMessageId":id,"priority":"later"})).unwrap();
        }
        let mut starts = Vec::new();
        let mut notices = Vec::new();
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let ev = events.recv().await.unwrap();
                if ev["type"] == "status_update" { notices.push(ev["message"].as_str().unwrap_or_default().to_owned()); }
                if ev["type"] == "turn_started" { starts.push(ev["clientMessageId"].clone()); }
                if ev["type"] == "done" && starts.len() == 2 { break; }
            }
        }).await.expect("queued messages must run after options_changed");
        assert_eq!(starts, vec![json!("queued-1"), json!("queued-2")]);
        assert!(notices.iter().any(|n|n=="jim reached its 95% cap; switched to alden"),"{notices:?}");
        assert_eq!(server.chats.phase("demo", &sid)["phase"], "idle");
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        let bound: String = db.query_row("SELECT account FROM managed_session_accounts WHERE session=? AND provider='claude'", [&sid], |r| r.get(0)).unwrap();
        assert_eq!(bound, "alden");
        assert_eq!(std::fs::read_to_string(st.cli_dir.join("argv.log")).unwrap().lines().count(), 2);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn all_capped_accounts_stop_initializing_and_show_a_waiting_report() {
    for fail_report in [false,true] {
    let st=setup(json!([]));
    let server=st.server.clone();
    crate::accounts::seed_claude_account(&server,"jim","sk-ant-oat-test-jim");
    crate::accounts::seed_claude_usage(&server,"jim",0.1,0.95);
    let sid=new_chat(&server);
    {
        let db=crate::storage::open_known(&server.home,Some(server.db_id)).unwrap();
        db.execute("INSERT INTO chat_spawns(child,parent) VALUES(?1,'manager')",[&sid]).unwrap();
        if fail_report {db.execute_batch("CREATE TRIGGER refuse_report BEFORE INSERT ON assistant_cards BEGIN SELECT RAISE(ABORT,'test report unavailable'); END;").unwrap();}
        let mut a=crate::accounts::store::account(&db,"claude","jim").unwrap().unwrap();
        a["usageCaps"]=json!({"weekly":95});
        crate::accounts::store::update(&db,"claude",&a).unwrap();
        crate::accounts::bind(&db,&sid,"claude","jim").unwrap();
    }
    let chat=open_for_delivery(server.clone(),"demo".into(),sid.clone()).await.unwrap();
    let mut events=chat.events();
    chat.submit(json!({"type":"message","content":"test","clientMessageId":"capped","_fromUserSocket":true})).unwrap();
    tokio::time::timeout(Duration::from_secs(15),async {
        while events.recv().await.unwrap()["type"]!="done" {}
    }).await.expect("cap refusal must end initializing");
    assert_eq!(server.chats.phase("demo",&sid)["phase"],"idle");
    let db=crate::storage::open_known(&server.home,Some(server.db_id)).unwrap();
    let status=crate::accounts::session_status::read(&db,&sid,"claude").unwrap();
    assert_eq!(status["turnStop"]["subtype"],"error_accounts_capped");
    assert_eq!(status["account"]["capState"]["blocked"]["cap"],95);
    let count:i64=db.query_row("SELECT count(*) FROM assistant_cards WHERE session_id=? AND status='open' AND json_extract(payload_json,'$.accountHold')=1",[&sid],|r|r.get(0)).unwrap();
    assert_eq!(count,if fail_report {0} else {1});
    assert!(!st.cli_dir.join("argv.log").exists(),"no provider request was sent");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_retry_setting_limits_actual_provider_failure_switches() {
    for maximum in [0,1,3] {
        let st=setup(json!([]));let server=st.server.clone();
        std::fs::write(st.cli_dir.join("reject-first.json"),"2").unwrap();
        for id in ["a","b","c"] {
            crate::accounts::seed_claude_account(&server,id,&format!("sk-ant-oat-test-{id}"));
            crate::accounts::seed_claude_usage(&server,id,0.1,0.1);
        }
        let sid=new_chat(&server);
        {let db=server._db_anchor.lock().unwrap();
            crate::accounts::bind(&db,&sid,"claude","a").unwrap();
            crate::basic::settings_store::put(&db,"account_max_retry",&json!(maximum)).unwrap();}
        let chat=open_for_delivery(server.clone(),"demo".into(),sid.clone()).await.unwrap();
        let mut events=chat.events();
        chat.submit(json!({"type":"message","content":"test","clientMessageId":"retry","_fromUserSocket":true})).unwrap();
        let mut errors=Vec::new();
        tokio::time::timeout(Duration::from_secs(20),async {
            loop {let ev=events.recv().await.unwrap();
                if ev["type"]=="error" {errors.push(ev["message"].clone());}
                if ev["type"]=="done" {break;}}
        }).await.expect("retry budget terminates");
        let starts=std::fs::read_to_string(st.cli_dir.join("argv.log")).unwrap().lines().count();
        assert_eq!(starts,if maximum==1{2}else{3});
        if maximum==1 {assert!(errors.iter().any(|e|e.as_str().unwrap_or_default().contains("configured retry limit")),"{errors:?}");}
        else {assert!(errors.is_empty(),"{errors:?}");}
    }
}

/// A browser frame cannot carry what only the server sets: `_internalOrigin` and the per-message options are dropped.
#[test]
fn a_ws_frame_reaches_the_actor_without_internal_origin_or_options() {
    let mut frame = json!({"type":"message","content":"x","_internalOrigin":"scheduler","_maxTurns":3,"_oneMContext":false,"_noPpmTools":true,"_noEcho":true});
    strip_server_fields(&mut frame);
    assert!(crate::assistant::full_mode::internal_origin(&frame).is_none());
    for k in ["_internalOrigin", "_maxTurns", "_oneMContext", "_noPpmTools", "_noEcho"] {
        assert!(frame.get(k).is_none(), "{k} survived");
    }
    assert_eq!(frame["_fromUserSocket"], true);
    assert_eq!(trace_origin(&frame), "ws");
}

/// ppm/47 G12(k): what TS sends when the live CLI cannot stop a shell, word for word: read next, sent by PPM, shown on no
/// device.
#[test]
fn a_shell_the_cli_cannot_stop_is_handed_to_the_model_in_ts_words() {
    let m = kill_shell_turn("b7x");
    assert_eq!(
        m["content"],
        r#"Call the KillShell tool with task_id "b7x" to stop that background command, then reply with just "Stopped."."#
    );
    assert_eq!((m["type"].as_str(), m["priority"].as_str()), (Some("message"), Some("next")));
    assert_eq!((m["_systemTurn"].as_bool(), m["_noEcho"].as_bool()), (Some(true), Some(true)));
    assert!(m.get("clientMessageId").is_none(), "no receipt: TS pushes it past the socket's message path");
}

/// ppm/47 review (a): a spy's task belongs to the chat's actor, so an actor that is gone (a panic or an abort drops it as a
/// normal end does) stops every spy it started, a background command's included: nothing keeps the chat's state or reads
/// the file on.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_spy_ends_with_the_actor_that_started_it() {
    use std::io::Write;
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().join("home"));
    let (events, mut rx) = broadcast::channel(64);
    let preview: Arc<Mutex<Preview>> = Default::default();
    let turn = Turn {
        provider: Provider::Claude,
        acp: None,
        claude_warm: None,
        cancel_origin: None,
        last_error: None,
        cards: Default::default(),
        acks: Default::default(),
        preview: preview.clone(),
        project: "demo".into(),
        server: server.clone(),
        id: "spy-1".into(),
        cwd: tmp.path().to_path_buf(),
        events,
        state: Arc::new(Mutex::new(json!({"sessionId":"spy-1","phase":"idle","pendingApproval":null}))),
        deleted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        delete_scope: server.chats.begin_scope(),
        started: true,
        queue: Default::default(),
        held_cards: Vec::new(),
        trace: Arc::new(Mutex::new(crate::session_trace::Recorder::new(
            (*server.home).clone(),
            "spy-1".into(),
            "claude",
            server.vault.scrubber.clone(),
            Box::new(Vec::new),
        ))),
        bash_spy_tasks: Default::default(),
    };
    let tasks = tmp.path().join("tasks");
    std::fs::create_dir_all(&tasks).unwrap();
    let out = tasks.join("bspy-actor.output");
    let marker = format!("spy-actor-{}", uuid::Uuid::new_v4());
    let command = format!("echo {marker}; sleep 30; echo end");
    let mut child = std::process::Command::new("bash")
        .args(["-c", &command])
        .stdout(std::fs::File::create(&out).unwrap())
        .spawn()
        .unwrap();
    turn.note_background_shell("Bash", "toolu_spy", &json!({"command": command, "run_in_background": true}));
    let first = loop {
        let ev = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("a frame").expect("recv");
        if ev["type"] == "bash_output" {
            break ev;
        }
    };
    assert_eq!(first["content"], format!("{marker}\n"));
    drop(turn);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let held = Arc::strong_count(&preview);
    std::fs::OpenOptions::new().append(true).open(&out).unwrap().write_all(b"after\n").unwrap();
    let mut late = Vec::new();
    let end = tokio::time::Instant::now() + Duration::from_millis(700);
    while let Ok(Ok(ev)) = tokio::time::timeout_at(end, rx.recv()).await {
        late.push(ev);
    }
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(held, 1, "no spy task keeps the chat's state once its actor is gone");
    assert!(late.iter().all(|ev| ev["type"] != "bash_output"), "a spy read on after its actor: {late:?}");
}

/// `OpenPolicy::Folder` is built only by the proxy and the schedule runner; `chat/socket.rs` only matches it.
#[test]
fn folder_policy_is_built_only_there() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut built = Vec::new();
    let mut stack = vec![src.clone()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if !name.ends_with(".rs") || name == "socket_internal_tests.rs" {
                continue;
            }
            let rel = path.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
            for line in std::fs::read_to_string(&path).unwrap().lines() {
                if line.contains("Folder(") && line.contains("OpenPolicy") && !line.contains("let OpenPolicy::Folder(") && !line.trim_start().starts_with("//") {
                    built.push(rel.clone());
                }
            }
        }
    }
    built.sort();
    assert_eq!(built, ["proxy/agent.rs", "schedules/run.rs"]);
    // No glob import could build it without naming the type.
    let socket = std::fs::read_to_string(src.join("chat/socket.rs")).unwrap();
    assert!(!socket.contains("OpenPolicy::*"));
}

/// `__internal__` is no project to any door but the folder opener, and the folder opener opens only an internal chat.
#[tokio::test]
async fn internal_chats_open_only_through_the_folder_opener() {
    let st = setup(json!([]));
    let server = st.server.clone();
    let loose = st.tmp.path().join("loose");
    let sid = uuid::Uuid::new_v4().to_string();
    {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        super::super::internal::ensure_row(&db, &sid, "Schedule: x", &loose.to_string_lossy()).unwrap();
    }
    let internal = super::super::internal::PROJECT.to_owned();
    for policy in [OpenPolicy::Any, OpenPolicy::ExistingProject { allow_design: false }] {
        assert!(open_session(server.clone(), internal.clone(), sid.clone(), Provider::Claude, policy).await.is_err());
    }
    // The WS upgrade greets an idle chat and opens nothing.
    assert!(matches!(
        open_session_inner(server.clone(), internal.clone(), sid.clone(), Provider::Claude, OpenPolicy::Upgrade).await,
        Ok(OpenResult::IdleOnly(_))
    ));
    assert!(server.chats.handle(&format!("{internal}/{sid}")).is_none());
    // Neither a project nor the Assistant owns it.
    assert!(open_for_delivery(server.clone(), "demo".into(), sid.clone()).await.is_err());
    assert!(open_assistant(server.clone(), sid.clone(), "claude").await.is_err());
    // The folder opener refuses a project's chat, and opens the internal one.
    let project_chat = new_chat(&server);
    assert!(open_in_folder(server.clone(), project_chat, OpenPolicy::Folder(loose.clone()), "x".into()).await.is_err());
    assert!(open_in_folder(server.clone(), sid.clone(), OpenPolicy::Any, "x".into()).await.is_err());
    let chat = open_in_folder(server.clone(), sid.clone(), OpenPolicy::Folder(loose.clone()), "x".into()).await.unwrap();
    assert!(server.chats.handle(&format!("{internal}/{sid}")).is_some());
    assert!(chat.live().card == false);
}

/// Registering the folder of a live internal chat moves its row and its live handle; the actor takes the project at
/// its next turn (nit 2). The folder matches through a trailing slash and a symlink (nit 1).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn registering_the_folder_moves_a_live_internal_chat_and_its_next_turn_runs_in_the_project() {
    let st = setup(json!([{"id":"r-push","tool":"Bash","input":{"command":"git push"}}]));
    let server = st.server.clone();
    let loose = st.tmp.path().join("loose");
    let sid = uuid::Uuid::new_v4().to_string();
    let chat = open_in_folder(server.clone(), sid.clone(), OpenPolicy::Folder(loose.clone()), "Schedule: nightly".into()).await.unwrap();
    // An internal turn first: it runs while the folder is still nobody's.
    let mut events = chat.events();
    let mut request = Request::new("scheduled", Origin::Scheduler);
    request.mode = Some("default".into());
    let turn = tokio::spawn({
        let chat = chat.clone();
        async move { internal_turn::run(&chat, &request, Duration::from_secs(60), |_| {}, std::future::pending()).await }
    });
    let req = loop {
        let ev = tokio::time::timeout(Duration::from_secs(20), events.recv()).await.expect("event").expect("recv");
        if ev["type"] == "approval_request" {
            break ev["requestId"].as_str().unwrap().to_owned();
        }
    };
    // Registered mid-turn, through a symlink and with a trailing slash.
    let link = st.tmp.path().join("loose-link");
    std::os::unix::fs::symlink(&loose, &link).unwrap();
    let body = json!({"path": format!("{}/", link.display()), "name": "loose"});
    let _ = api::add(axum::extract::State(server.clone()), crate::body::Body(body, std::marker::PhantomData)).await.unwrap();
    let internal = super::super::internal::PROJECT;
    assert!(server.chats.handle(&format!("{internal}/{sid}")).is_none());
    let moved = server.chats.handle(&format!("loose/{sid}")).expect("the live handle moved with its row");
    assert_eq!(moved.project, "loose");
    {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        let project: Option<String> = db.query_row("SELECT project FROM chat_sessions WHERE id=?1", [&sid], |r| r.get(0)).unwrap();
        assert_eq!(project.as_deref(), Some("loose"));
        assert!(!super::super::internal::is_internal(&db, &sid).unwrap());
    }
    // The running turn ends as it began.
    answer_in_chat(&server, &format!("loose/{sid}"), &req, true).await;
    assert!(turn.await.unwrap().ok);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(unread(&server, &sid).is_empty());
    // A person's next turn runs in the project: its notification names it.
    let chat = open_for_delivery(server.clone(), "loose".into(), sid.clone()).await.unwrap();
    let mut events = chat.events();
    chat.submit(json!({"type":"message","content":"hi","permissionMode":"default","clientMessageId":"p","_fromUserSocket":true})).unwrap();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(20), events.recv()).await.expect("event").expect("recv");
        match ev["type"].as_str() {
            Some("approval_request") => {
                assert!(server.chats.running(Some("loose")).iter().any(|r| r["sessionId"] == sid.as_str()));
                answer_in_chat(&server, &format!("loose/{sid}"), ev["requestId"].as_str().unwrap(), true).await;
            }
            Some("done") => break,
            _ => {}
        }
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let rows = unread(&server, &sid);
    assert!(!rows.is_empty() && rows.iter().all(|(_, p)| p.as_deref() == Some("loose")), "{rows:?}");
}

/// A turn that ends before it starts (Claude Code no longer has the chat's history) reaches the internal caller at once,
/// with the actor's reason, as the reference's generator hands it over; it does not wait out the start guard or the
/// caller's timeout.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_internal_turn_that_ends_before_it_starts_reports_why_at_once() {
    let st = setup(json!([]));
    let server = st.server.clone();
    let loose = st.tmp.path().join("loose");
    crate::chat::history::set_test_claude_base(&loose, &st.tmp.path().join("no-transcripts"));
    let sid = uuid::Uuid::new_v4().to_string();
    {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        super::super::internal::ensure_row(&db, &sid, "Schedule: x", &loose.to_string_lossy()).unwrap();
        // Claude Code once held this conversation.
        db.execute("INSERT INTO claude_started_sessions(id) VALUES (?1)", [&sid]).unwrap();
    }
    let chat = open_in_folder(server.clone(), sid.clone(), OpenPolicy::Folder(loose.clone()), "Schedule: x".into()).await.unwrap();
    let began = std::time::Instant::now();
    let request = Request::new("scheduled", Origin::Scheduler);
    let out = internal_turn::run(&chat, &request, Duration::from_secs(60), |_| {}, std::future::pending()).await;
    assert!(began.elapsed() < Duration::from_secs(10), "{:?}", began.elapsed());
    assert!(!out.ok && !out.timed_out && !out.started, "{out:?}");
    assert_eq!(out.subtype.as_deref(), Some("error_session_missing"));
    assert!(out.error.as_deref().unwrap_or("").contains("no longer has this chat's history"), "{out:?}");
}

/// A group's member or router chat is an ordinary chat of the project whose CLI starts in the group's own folder, which can
/// differ from the project's (TS creates the session with the group's `projectPath`). The opener still refuses an internal
/// chat and a chat of no project.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_group_chat_runs_in_the_groups_folder() {
    let st = setup(json!([]));
    let server = st.server.clone();
    // The group's folder has a CLI of its own, so the one that answers says where the chat started.
    let folder = st.tmp.path().join("demo-historic");
    let own_cli = st.tmp.path().join("cli-historic");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir_all(&own_cli).unwrap();
    std::fs::copy(st.cli_dir.join("fake-claude.py"), own_cli.join("fake-claude.py")).unwrap();
    std::fs::write(own_cli.join("steps.json"), "[]").unwrap();
    set_test_cli(&folder, own_cli.join("fake-claude.py").as_os_str());
    let sid = new_chat(&server);
    let chat = open_for_delivery_in(server.clone(), "demo".into(), sid.clone(), folder.clone()).await.unwrap();
    let request = Request::new("member turn", Origin::GroupChat);
    let out = internal_turn::run(&chat, &request, Duration::from_secs(60), |_| {}, std::future::pending()).await;
    assert!(out.ok, "{out:?}");
    assert!(own_cli.join("argv.log").is_file(), "the CLI started in the group's folder");
    assert!(!st.cli_dir.join("argv.log").exists(), "not in the project's");
    assert!(server.chats.handle(&format!("demo/{sid}")).is_some(), "an ordinary chat of the project");
    // Neither an internal chat nor a chat of no project opens this way.
    let internal = uuid::Uuid::new_v4().to_string();
    {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        super::super::internal::ensure_row(&db, &internal, "Schedule: x", &folder.to_string_lossy()).unwrap();
    }
    assert!(open_for_delivery_in(server.clone(), "demo".into(), internal, folder.clone()).await.is_err());
    assert!(open_for_delivery_in(server.clone(), "demo".into(), uuid::Uuid::new_v4().to_string(), folder.clone()).await.is_err());
}

/// A person's message reaches an idle chat first and the internal message right after it: the internal one waits in the
/// queue, and its outcome is its own turn's, however long the person's turn holds a card (past `START_GUARD`) and
/// whether the actor names turns (`turn_started`, switch off) or only the CLI's prompt hook does (switch on).
async fn a_turn_in_front(host_turns: bool, hold: Duration) {
    a_turn_in_front_with(host_turns, hold, false).await;
}

/// `gap`: another thread's event lands between the internal message's `message_accepted` and the queue it goes into.
async fn a_turn_in_front_with(host_turns: bool, hold: Duration, gap: bool) {
    let st = setup(json!([{"id":"r-push","tool":"Bash","input":{"command":"git push origin main"}}]));
    if host_turns {
        set_test_host_turns(&st.proj);
    }
    if gap {
        set_test_gap_events(&st.proj);
    }
    let server = st.server.clone();
    let sid = new_chat(&server);
    let key = format!("demo/{sid}");
    let chat = open_for_delivery(server.clone(), "demo".into(), sid.clone()).await.unwrap();
    let mut events = chat.events();
    chat.submit(json!({"type":"message","content":"person","permissionMode":"default","clientMessageId":"person-1","_fromUserSocket":true}))
        .unwrap();
    let mut request = Request::new("internal", Origin::Scheduler);
    request.mode = Some("default".into());
    let turn = tokio::spawn({
        let chat = chat.clone();
        async move { internal_turn::run(&chat, &request, Duration::from_secs(90), |_| {}, std::future::pending()).await }
    });
    let answering = tokio::spawn({
        let server = server.clone();
        async move {
            while let Ok(ev) = events.recv().await {
                if ev["type"] == "approval_request" {
                    let req = ev["requestId"].as_str().unwrap().to_owned();
                    if req == "r-push-1" {
                        tokio::time::sleep(hold).await;
                    }
                    answer_in_chat(&server, &key, &req, true).await;
                }
            }
        }
    });
    let out = tokio::time::timeout(Duration::from_secs(90), turn).await.expect("the internal turn ends").unwrap();
    answering.abort();
    assert!(out.ok, "{out:?}");
    assert_eq!(out.text, "answer 2", "its own turn's answer, never the person's");
    assert_eq!(out.started, !host_turns, "{out:?}");
    drop(st.tmp);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_persons_turn_in_front_leaves_the_internal_turn_its_own_answer() {
    a_turn_in_front(false, Duration::ZERO).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_persons_turn_in_front_holding_a_card_past_the_start_guard_leaves_the_internal_turn_its_own_answer() {
    a_turn_in_front(false, Duration::from_secs(16)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_persons_turn_in_front_leaves_the_internal_turn_its_own_answer_with_turns_named_by_the_prompt_hook() {
    a_turn_in_front(true, Duration::ZERO).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_persons_turn_in_front_holding_a_card_past_the_start_guard_with_turns_named_by_the_prompt_hook() {
    a_turn_in_front(true, Duration::from_secs(16)).await;
}

/// Stop, or the time limit, while the internal message still waits behind a person's turn: the message is withdrawn and
/// never runs, and the person's turn goes on to its own answer.
async fn ending_a_message_that_waits(by_stop: bool) {
    ending_a_message_that_waits_with(by_stop, false).await;
}

async fn ending_a_message_that_waits_with(by_stop: bool, gap: bool) {
    let st = setup(json!([{"id":"r-push","tool":"Bash","input":{"command":"git push origin main"}}]));
    if gap {
        set_test_gap_events(&st.proj);
    }
    let server = st.server.clone();
    let sid = new_chat(&server);
    let key = format!("demo/{sid}");
    let chat = open_for_delivery(server.clone(), "demo".into(), sid.clone()).await.unwrap();
    let mut events = chat.events();
    chat.submit(json!({"type":"message","content":"person","permissionMode":"default","clientMessageId":"person-1","_fromUserSocket":true}))
        .unwrap();
    let mut request = Request::new("internal", Origin::GroupChat);
    request.mode = Some("default".into());
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let limit = if by_stop { Duration::from_secs(60) } else { Duration::from_secs(2) };
    let mut turn = Some(tokio::spawn({
        let chat = chat.clone();
        async move {
            internal_turn::run(&chat, &request, limit, |_| {}, async {
                let _ = stop_rx.await;
            })
            .await
        }
    }));
    let mut cards = Vec::new();
    let mut stop_tx = Some(stop_tx);
    let person_done = loop {
        let ev = tokio::time::timeout(Duration::from_secs(20), events.recv()).await.expect("event").expect("recv");
        match ev["type"].as_str() {
            Some("approval_request") => {
                let req = ev["requestId"].as_str().unwrap().to_owned();
                if req == "r-push-1" {
                    if by_stop {
                        stop_tx.take().unwrap().send(()).unwrap();
                    }
                    let out = tokio::time::timeout(Duration::from_secs(10), turn.take().unwrap())
                        .await
                        .expect("the internal turn ends while the person's card waits")
                        .unwrap();
                    assert!(!out.ok && !out.started, "{out:?}");
                    if by_stop {
                        assert!(out.stopped && out.error.as_deref() == Some("Stopped"), "{out:?}");
                    } else {
                        assert!(out.timed_out, "{out:?}");
                    }
                }
                answer_in_chat(&server, &key, &req, true).await;
                cards.push(req);
            }
            Some("done") => break ev,
            _ => {}
        }
    };
    assert_eq!(person_done["resultSubtype"], "success", "the person's turn was not cancelled: {person_done}");
    // The withdrawn message never runs.
    let quiet = tokio::time::timeout(Duration::from_millis(1500), async {
        loop {
            let ev = events.recv().await.expect("recv");
            if matches!(ev["type"].as_str(), Some("turn_started" | "approval_request" | "done")) {
                return ev;
            }
        }
    })
    .await;
    assert!(quiet.is_err(), "a withdrawn message ran: {quiet:?}");
    assert_eq!(cards, ["r-push-1"]);
    let state = chat.state();
    assert_eq!(state["phase"], "idle");
    assert!(state["queue"].as_array().is_none_or(Vec::is_empty), "{state}");
    let answers = std::fs::read_to_string(st.cli_dir.join("answers.jsonl")).unwrap_or_default();
    assert_eq!(answers.lines().count(), 1, "one turn's card reached the CLI");
    drop(st.tmp);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stopping_a_message_that_waits_behind_a_persons_turn_withdraws_it() {
    ending_a_message_that_waits(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_message_that_times_out_behind_a_persons_turn_is_withdrawn() {
    ending_a_message_that_waits(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_event_landing_between_accept_and_queue_leaves_the_internal_turn_its_own_answer() {
    a_turn_in_front_with(false, Duration::ZERO, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stopping_after_an_event_landed_between_accept_and_queue_still_leaves_the_turn_in_front() {
    ending_a_message_that_waits_with(true, true).await;
}

/// The reader falls behind past its message's `user_message` (more than the chat's 512 buffered events): it still finds
/// its turn, through the id of the message the actor took last, and says it lagged instead of waiting out a guard.
/// One thread, so the burst the actor sends cannot be read as it goes.
#[tokio::test(flavor = "current_thread")]
async fn a_reader_that_lags_past_its_turns_start_finds_it_and_says_it_lagged() {
    let st = setup(json!([]));
    set_test_flood_on_take(&st.proj);
    let server = st.server.clone();
    let sid = new_chat(&server);
    let chat = open_for_delivery(server.clone(), "demo".into(), sid.clone()).await.unwrap();
    chat.submit(json!({"type":"message","content":"person","permissionMode":"default","clientMessageId":"person-1","_fromUserSocket":true}))
        .unwrap();
    let mut request = Request::new("internal", Origin::Scheduler);
    request.mode = Some("default".into());
    let started = std::time::Instant::now();
    let out = tokio::time::timeout(
        Duration::from_secs(60),
        internal_turn::run(&chat, &request, Duration::from_secs(60), |_| {}, std::future::pending()),
    )
    .await
    .expect("the internal turn ends");
    assert!(!out.ok && !out.timed_out, "{out:?}");
    assert!(out.error.as_deref().is_some_and(|e| e.contains("lagged")), "{out:?}");
    assert_eq!(out.text, "answer 2", "what it read is its own turn's");
    assert!(started.elapsed() < Duration::from_secs(10), "found at once, not after the start guard: {:?}", started.elapsed());
    drop(st.tmp);
}

/// The reader falls behind during the person's turn in front, before its own message is taken: everything it missed was
/// that turn's, so its own turn, read whole, is a plain success.
#[tokio::test(flavor = "current_thread")]
async fn a_reader_that_lags_only_during_the_turn_in_front_reports_its_own_turn_as_usual() {
    let st = setup(json!([]));
    set_test_flood_on_queued_accept(&st.proj);
    let server = st.server.clone();
    let sid = new_chat(&server);
    let chat = open_for_delivery(server.clone(), "demo".into(), sid.clone()).await.unwrap();
    chat.submit(json!({"type":"message","content":"person","permissionMode":"default","clientMessageId":"person-1","_fromUserSocket":true}))
        .unwrap();
    let mut request = Request::new("internal", Origin::Scheduler);
    request.mode = Some("default".into());
    let out = tokio::time::timeout(
        Duration::from_secs(60),
        internal_turn::run(&chat, &request, Duration::from_secs(60), |_| {}, std::future::pending()),
    )
    .await
    .expect("the internal turn ends");
    assert!(out.ok, "{out:?}");
    assert_eq!(out.text, "answer 2");
    assert_eq!(out.error, None);
    drop(st.tmp);
}

/// The reader falls behind as its message is taken, with the end of the turn in front still in what it can read: its
/// turn starts at its own `user_message`, so neither that turn's text nor its `done` is taken for its own.
#[tokio::test(flavor = "current_thread")]
async fn a_reader_that_lags_at_the_turn_boundary_reads_only_its_own_turn() {
    let st = setup(json!([]));
    set_test_stale_tail_on_take(&st.proj);
    let server = st.server.clone();
    let sid = new_chat(&server);
    let chat = open_for_delivery(server.clone(), "demo".into(), sid.clone()).await.unwrap();
    chat.submit(json!({"type":"message","content":"person","permissionMode":"default","clientMessageId":"person-1","_fromUserSocket":true}))
        .unwrap();
    let mut request = Request::new("internal", Origin::Scheduler);
    request.mode = Some("default".into());
    let mut streamed = String::new();
    let out = tokio::time::timeout(
        Duration::from_secs(60),
        internal_turn::run(&chat, &request, Duration::from_secs(60), |t| streamed.push_str(t), std::future::pending()),
    )
    .await
    .expect("the internal turn ends");
    assert!(out.ok, "{out:?}");
    assert_eq!(out.text, "answer 2");
    assert_eq!(streamed, "answer 2", "nothing of the turn in front reached the caller");
    drop(st.tmp);
}

/// The reader falls behind after its own turn has ended, past that turn's `done`, the chat going idle and the start of the
/// next message's turn (a person's, queued behind it): nothing of that next turn may be read as its own, neither streamed
/// to the caller nor kept as its text. The reader is held inside `on_text` while the actor runs on, so the burst is real.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reader_that_lags_past_its_turns_end_never_reads_the_next_turn() {
    let st = setup(json!([]));
    set_test_flood_on_take(&st.proj);
    let server = st.server.clone();
    let sid = new_chat(&server);
    let chat = open_for_delivery(server.clone(), "demo".into(), sid.clone()).await.unwrap();
    let mut watch = chat.events();
    let mut request = Request::new("internal", Origin::Scheduler);
    request.mode = Some("default".into());
    let streamed = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let turn = tokio::spawn({
        let chat = chat.clone();
        let streamed = streamed.clone();
        async move {
            internal_turn::run(
                &chat,
                &request,
                Duration::from_secs(60),
                move |t| {
                    let first = streamed.lock().unwrap().is_empty();
                    streamed.lock().unwrap().push_str(t);
                    if first {
                        // The actor ends this turn, takes the person's message and floods past the buffer meanwhile.
                        std::thread::sleep(Duration::from_secs(4));
                    }
                },
                std::future::pending(),
            )
            .await
        }
    });
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(20), watch.recv()).await.expect("event").expect("recv");
        if ev["type"] == "message_accepted" {
            break;
        }
    }
    drop(watch);
    // Taken in while the internal turn runs, so it waits in the queue behind it (the flood comes as it is taken).
    chat.submit(json!({"type":"message","content":"person","permissionMode":"default","priority":"later","clientMessageId":"person-1","_fromUserSocket":true}))
        .unwrap();
    let out = tokio::time::timeout(Duration::from_secs(60), turn).await.expect("the internal turn ends").unwrap();
    let streamed = streamed.lock().unwrap().clone();
    assert!(!out.ok && !out.timed_out, "{out:?}");
    assert!(out.error.as_deref().is_some_and(|e| e.contains("lagged")), "{out:?}");
    assert!(!streamed.contains("answer 2"), "the next turn's text reached the caller: {streamed:?}");
    assert!(!out.text.contains("answer 2"), "the next turn's text was kept as its own: {out:?}");
    assert_eq!(out.text, "answer 1", "{out:?}");
    drop(st.tmp);
}

/// The reader falls behind past its own turn's `done` while the actor opens a turn that names no message: an ACP
/// auto-continue (`user_message` with no id) or, under the SDK host, a turn the CLI starts itself (`turn_started` with no
/// id). That turn's text is never read as its own. One thread, so the burst cannot be read as it goes.
async fn a_reader_that_lags_into_a_turn_naming_no_message(start: &'static str) {
    let st = setup(json!([]));
    set_test_idless_turn_after_done(&st.proj, start);
    let server = st.server.clone();
    let sid = new_chat(&server);
    let chat = open_for_delivery(server.clone(), "demo".into(), sid.clone()).await.unwrap();
    let mut request = Request::new("internal", Origin::Scheduler);
    request.mode = Some("default".into());
    let mut streamed = String::new();
    let out = tokio::time::timeout(
        Duration::from_secs(60),
        internal_turn::run(&chat, &request, Duration::from_secs(60), |t| streamed.push_str(t), std::future::pending()),
    )
    .await
    .expect("the internal turn ends");
    assert!(!out.ok && !out.timed_out, "{out:?}");
    assert!(out.error.as_deref().is_some_and(|e| e.contains("lagged")), "{out:?}");
    assert!(!streamed.contains("continued"), "the next turn's text reached the caller: {streamed:?}");
    assert!(!out.text.contains("continued"), "the next turn's text was kept as its own: {out:?}");
    if start == "dropped" {
        // What the actor wrote for the turn naming no message is no message id at all, so no reader takes it for its own.
        let taken = chat.taken().unwrap_or_default();
        assert!(taken.starts_with(TAKEN_WITHOUT_MESSAGE) && uuid::Uuid::parse_str(&taken).is_err(), "{taken:?}");
    }
    drop(st.tmp);
}

/// Its turn's `done` and both events that open the next turn are among what it missed: only the actor's note of what it
/// took last (`taken`) still tells it that turn is not its own.
#[tokio::test(flavor = "current_thread")]
async fn a_reader_that_lags_past_the_start_of_a_turn_naming_no_message_never_reads_it() {
    a_reader_that_lags_into_a_turn_naming_no_message("dropped").await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_reader_that_lags_into_an_auto_continue_never_reads_it() {
    a_reader_that_lags_into_a_turn_naming_no_message("user_message").await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_reader_that_lags_into_a_turn_the_cli_starts_itself_never_reads_it() {
    a_reader_that_lags_into_a_turn_naming_no_message("turn_started").await;
}

/// The CLI carries on by itself once a background task outlives the turn (Claude without the SDK host): the turn it opens
/// names no message and sends no event of its own. The reader is held inside `on_text` while the actor sends that turn's
/// `done`, the task's output past the buffer and, `pause` seconds later, the new turn: with no pause the new turn has
/// begun before the reader sees the lag; with one it begins after.
async fn a_reader_that_lags_into_the_clis_own_followup(pause: u64) {
    let st = setup(json!([]));
    std::fs::write(st.cli_dir.join("followup.json"), json!({"pause": pause}).to_string()).unwrap();
    let server = st.server.clone();
    let sid = new_chat(&server);
    let chat = open_for_delivery(server.clone(), "demo".into(), sid.clone()).await.unwrap();
    let mut request = Request::new("internal", Origin::Scheduler);
    request.mode = Some("default".into());
    let streamed = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let out = tokio::time::timeout(Duration::from_secs(60), {
        let streamed = streamed.clone();
        let chat = chat.clone();
        async move {
            internal_turn::run(
                &chat,
                &request,
                Duration::from_secs(60),
                move |t| {
                    let first = streamed.lock().unwrap().is_empty();
                    streamed.lock().unwrap().push_str(t);
                    if first {
                        std::thread::sleep(Duration::from_secs(4));
                    }
                },
                std::future::pending(),
            )
            .await
        }
    })
    .await
    .expect("the internal turn ends");
    let streamed = streamed.lock().unwrap().clone();
    assert!(!out.ok && !out.timed_out, "{out:?}");
    assert!(out.error.as_deref().is_some_and(|e| e.contains("lagged")), "{out:?}");
    assert!(!streamed.contains("followup"), "the CLI's own turn reached the caller: {streamed:?}");
    assert!(!out.text.contains("followup"), "the CLI's own turn was kept as its own: {out:?}");
    assert_eq!(out.text, "answer 1", "{out:?}");
    drop(st.tmp);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reader_that_lags_past_a_followup_turns_start_never_reads_it() {
    a_reader_that_lags_into_the_clis_own_followup(0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reader_that_lagged_before_a_followup_turn_began_never_reads_it() {
    a_reader_that_lags_into_the_clis_own_followup(6).await;
}

/// ppm/56: a retry resent the prompt with the uuid it was first sent with; the new CLI resumes a transcript holding that
/// uuid, skips the message as a duplicate, and the turn waits forever. TS's `buildRetryMsg` sends it without one.
#[test]
fn a_retried_prompt_goes_without_its_uuid_or_priority() {
    let sent = json!({"type":"user","uuid":"q-1","priority":"next","session_id":"s","parent_tool_use_id":null,"message":{"role":"user","content":"Okay em"}});
    assert_eq!(
        retry_frame(&sent),
        json!({"type":"user","session_id":"s","parent_tool_use_id":null,"message":{"role":"user","content":"Okay em"}}),
    );
    assert_eq!(sent["uuid"], "q-1", "the frame kept for the turn is not changed");
}

/// ppm/109: PPM ending the SDK host on purpose is no error once the turn was answered (only background work or the
/// CLI's own follow-up turn was left to read); a crash or hang, or a turn still being answered, is one.
#[test]
fn only_a_purposeful_host_end_after_the_answer_is_quiet() {
    assert!(ends_without_error(true, true, false));
    assert!(ends_without_error(true, false, true));
    assert!(!ends_without_error(true, false, false), "mid-answer: the turn was cut");
    assert!(!ends_without_error(false, true, true), "a crash or a hang is a failure");
}

/// ppm/273: the turn the CLI opens by itself for a finished background task cannot move to another account, so when the
/// chat's account reached its usage cap while the task ran, that turn is stopped before it spends, with a stop the chat
/// keeps (`error_accounts_capped`) saying why and how to go on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_clis_own_followup_on_an_account_at_its_cap_is_stopped() {
    let st = setup(json!([]));
    std::fs::write(st.cli_dir.join("followup.json"), json!({"pause": 4}).to_string()).unwrap();
    let server = st.server.clone();
    crate::accounts::seed_claude_account(&server, "lent", "sk-ant-oat-lent");
    crate::accounts::seed_claude_usage(&server, "lent", 0.10, 0.50);
    let sid = new_chat(&server);
    let chat = open_for_delivery(server.clone(), "demo".into(), sid.clone()).await.unwrap();
    let mut request = Request::new("internal", Origin::Scheduler);
    request.mode = Some("default".into());
    let out = tokio::time::timeout(
        Duration::from_secs(60),
        internal_turn::run(&chat, &request, Duration::from_secs(60), |_| {}, std::future::pending()),
    )
    .await
    .expect("the internal turn ends");
    assert!(out.ok, "{out:?}");
    assert_eq!(out.text, "answer 1");
    // While the background task still runs, the account crosses the cap its lender set.
    {
        crate::accounts::seed_claude_usage(&server, "lent", 0.10, 0.96);
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        let mut a = crate::accounts::store::account(&db, "claude", "lent").unwrap().unwrap();
        a["usageCaps"] = json!({"weekly": 95});
        crate::accounts::store::update(&db, "claude", &a).unwrap();
    }
    let stop = {
        let mut found = None;
        for _ in 0..100 {
            let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
            let row: Option<String> = db
                .query_row("SELECT stop FROM chat_turn_stops WHERE id=?1", [&sid], |r| r.get(0))
                .ok();
            if let Some(raw) = row {
                found = Some(serde_json::from_str::<Value>(&raw).unwrap());
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        found.expect("the follow-up turn was stopped with a stop the chat keeps")
    };
    assert_eq!(stop["subtype"], "error_accounts_capped", "{stop}");
    let message = stop["message"].as_str().unwrap_or("");
    assert!(message.starts_with("lent reached its usage cap, so this chat stopped.\n"), "{message}");
    assert!(message.contains("lent: weekly cap 95% (96% used"), "{message}");
    drop(st.tmp);
}

/// A chat recorded on a provider this build does not run (the TS import keeps such a name as it found it) is refused,
/// as TS finds no registered provider of that name, and never opened as a Claude chat under that id (ppm/70).
#[tokio::test]
async fn a_chat_on_a_provider_this_build_does_not_run_is_refused_never_opened_as_claude() {
    let st = setup(json!([]));
    let server = st.server.clone();
    let sid = new_chat(&server);
    {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        db.execute("INSERT INTO other_chat_providers(id,provider) VALUES(?1,'gemini')", [&sid]).unwrap();
    }
    let refused = |r: Result<Handle, api::Failure>| match r {
        Ok(_) => panic!("opened a gemini chat"),
        Err(e) => e.1,
    };
    for policy in [OpenPolicy::Any, OpenPolicy::ExistingProject { allow_design: false }] {
        let why = refused(open_session(server.clone(), "demo".into(), sid.clone(), Provider::Claude, policy).await);
        assert_eq!(why, "Chat transport for provider \"gemini\" is unavailable");
    }
    assert!(open_for_delivery(server.clone(), "demo".into(), sid.clone()).await.is_err());
    assert!(server.chats.handle(&format!("demo/{sid}")).is_none());
}

/// ppm/481 (found reading the code): the end of an internal-origin turn (a prompt schedule run, a group chat member, an
/// agent proxy turn) is on no lifecycle event: `publish_end` skips `internal` turns (socket.rs, `ports::get().filter(|_|!internal)`)
/// and `internal_turns_get_none_of_the_sockets_extras_and_a_persons_turn_gets_them_back` pins that on purpose, as TS runs them
/// outside the chat socket. So when the CLI's own follow-up of such a run is stopped at an account cap, nothing that listens to
/// the lifecycle (the chat alerts that tell a chat's manager, the stall watch) hears of it: the chat stands still unseen.
/// This is the test of the behaviour wanted: red until such a stop is on the lifecycle, or told another way for every origin.
#[ignore = "red on purpose (ppm/481): an internal-origin turn's stop is on no lifecycle event, so the chat alerts cannot see it; to be split into its own task"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_stop_of_an_internal_turns_follow_up_reaches_the_lifecycle() {
    let _ports = crate::assistant::telegram::inbound::tests::PORTS_LOCK.lock().await;
    let st = setup(json!([]));
    std::fs::write(st.cli_dir.join("followup.json"), json!({"pause": 4}).to_string()).unwrap();
    let server = st.server.clone();
    crate::assistant::chat_control::install(server.clone());
    let mut lifecycle = crate::assistant::telegram::ports::get().unwrap().lifecycle.subscribe();
    crate::accounts::seed_claude_account(&server, "lent", "sk-ant-oat-lent");
    crate::accounts::seed_claude_usage(&server, "lent", 0.10, 0.50);
    let sid = new_chat(&server);
    let chat = open_for_delivery(server.clone(), "demo".into(), sid.clone()).await.unwrap();
    let mut request = Request::new("internal", Origin::Scheduler);
    request.mode = Some("default".into());
    let out = tokio::time::timeout(
        Duration::from_secs(60),
        internal_turn::run(&chat, &request, Duration::from_secs(60), |_| {}, std::future::pending()),
    )
    .await
    .expect("the internal turn ends");
    assert!(out.ok, "{out:?}");
    {
        crate::accounts::seed_claude_usage(&server, "lent", 0.10, 0.96);
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        let mut a = crate::accounts::store::account(&db, "claude", "lent").unwrap().unwrap();
        a["usageCaps"] = json!({"weekly": 95});
        crate::accounts::store::update(&db, "claude", &a).unwrap();
    }
    // The follow-up is stopped (the chat keeps the stop), as the test above shows.
    for _ in 0..100 {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        if db.query_row("SELECT count(*) FROM chat_turn_stops WHERE id=?1", [&sid], |r| r.get::<_, i64>(0)).unwrap() > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let names = lifecycle_names(&mut lifecycle, &sid);
    assert!(names.iter().any(|n| n == "TurnEnded"), "the stop is on the lifecycle: {names:?}");
    drop(st.tmp);
}
