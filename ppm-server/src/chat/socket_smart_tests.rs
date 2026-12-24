//! Smart approvals on the Claude approval path, end to end through a scripted CLI: what runs without
//! a card, what the card shows, the judge's verdicts and marks, and what the trace keeps.

use super::*;

/// The fake CLI: after the handshake and the prompt, each step optionally streams a `tool_use`, then
/// asks PreToolUse through its `callback` (`approve-write` unless named), or `can_use_tool` when the step
/// says `canUseTool`; every answer is appended to
/// `answers.jsonl`, and the initialize request is kept in `init.json`.
const FAKE_CLI: &str = r#"#!/usr/bin/env python3
import json, os, sys
here = os.path.dirname(os.path.abspath(__file__))
steps = json.load(open(os.path.join(here, "steps.json")))
out = open(os.path.join(here, "answers.jsonl"), "a")

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def recv():
    line = sys.stdin.readline()
    return json.loads(line) if line else None

init = recv()
json.dump(init, open(os.path.join(here, "init.json"), "w"))
send({"type": "control_response", "response": {"subtype": "success", "request_id": init["request_id"], "response": {}}})
user = recv()
sid = user["session_id"]
for step in steps:
    if step.get("toolUseId"):
        send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "a-" + step["id"],
              "message": {"role": "assistant", "content": [{"type": "tool_use", "id": step["toolUseId"], "name": step["tool"], "input": step["input"]}]}})
    if step.get("canUseTool"):
        request = {"subtype": "can_use_tool", "tool_name": step["tool"], "input": step["input"]}
    else:
        request = {"subtype": "hook_callback", "callback_id": step.get("callback", "approve-write"),
                   "input": {"hook_event_name": "PreToolUse", "tool_name": step["tool"], "tool_input": step["input"]}}
    send({"type": "control_request", "request_id": step["id"], "request": request})
    answer = recv()
    out.write(json.dumps(answer["response"]) + "\n")
    out.flush()
send({"type": "result", "subtype": "success", "session_id": sid, "is_error": False, "result": "ok"})
"#;

struct Run {
    cards: Vec<Value>,
    auto: Vec<Value>,
    /// The CLI's answers by request id: `allow`, `deny` or `{}` (no decision).
    answers: HashMap<String, Value>,
    /// The mode the turn recorded as the one its subprocess started in (what the schedule routes answer while it runs).
    live_mode: Option<String>,
    /// The whole response the CLI was given, by request id.
    responses: HashMap<String, Value>,
    /// The hooks the CLI was initialized with.
    init: Value,
}

async fn run_turn(server: &Server, proj: &std::path::Path, dir: &std::path::Path, sid: &str, mode: &str, steps: Value, deny: &[&str], flags: Value) -> Run {
    run_turn_in("demo", server, proj, dir, sid, mode, steps, deny, flags).await
}

/// `mode` empty sends no `permissionMode` at all: the turn runs in what the chat or its provider says.
async fn run_turn_in(project: &str, server: &Server, proj: &std::path::Path, dir: &std::path::Path, sid: &str, mode: &str, steps: Value, deny: &[&str], flags: Value) -> Run {
    std::fs::create_dir_all(dir).unwrap();
    let cli_path = dir.join("fake-claude.py");
    crate::test_fakes::write_fake(&cli_path, &FAKE_CLI);
    std::fs::write(dir.join("steps.json"), steps.to_string()).unwrap();

    let (events_tx, mut events_rx) = broadcast::channel(256);
    let state = Arc::new(Mutex::new(json!({"sessionId":sid,"phase":"idle","pendingApproval":null})));
    let cards: Arc<Mutex<Cards>> = Default::default();
    let preview: Arc<Mutex<Preview>> = Default::default();
    let (cmd_tx, cmd_rx) = mpsc::channel(16);
    let (wakes_tx, wakes_rx) = mpsc::channel(4);
    let (deleted_tx, deleted_rx) = tokio::sync::watch::channel(false);
    let delete_scope = server.chats.begin_scope();
    let deleted = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (cards_watch, state_watch) = (cards.clone(), state.clone());
    let mut turn = Turn {
        provider: Provider::Claude,
        acp: None,
        claude_warm: None,
        cancel_origin: None,
        last_error: None,
        cards: cards.clone(),
        acks: Default::default(),
        preview: preview.clone(),
        project: project.into(),
        server: server.clone(),
        id: sid.to_owned(),
        cwd: proj.to_path_buf(),
        events: events_tx.clone(),
        state: state.clone(),
        deleted: deleted.clone(),
        delete_scope: delete_scope.clone(),
        started: false,
        queue: Default::default(),
        held_cards: Vec::new(),
        trace: Arc::new(Mutex::new(crate::session_trace::Recorder::new(
            (*server.home).clone(),
            sid.to_owned(),
            "claude",
            server.vault.scrubber.clone(),
            Box::new(Vec::new),
        ))),
        bash_spy_tasks: Default::default(),
    };
    server.chats.0.lock().unwrap().insert(
        format!("{project}/{sid}"),
        Handle {
            server: server.weak.clone(),
            project_path: proj.to_path_buf(),
            project: project.into(),
            provider: Provider::Claude,
            wakes: wakes_tx,
            deleted_signal: deleted_tx,
            acks: turn.acks.clone(),
            ack_timeout: std::time::Duration::from_secs(10),
            cards,
            tab_results: broadcast::channel(1).0,
            preview: preview.clone(),
            commands: cmd_tx.clone(),
            events: events_tx,
            state,
            deleted,
            delete_scope,
        },
    );
    let mut inbox = CommandInbox::new(cmd_rx, wakes_rx, deleted_rx, turn.acks.clone());
    inbox.requests = Some(preview.clone());
    // The person's words reach the judge as the request it weighs.
    preview.lock().unwrap().requests.note(&json!({"type":"message","content":"build it and ship","_fromUserSocket":true}));
    let cli = cli_path.as_os_str().to_os_string();
    let mode = mode.to_owned();
    let exec = tokio::spawn(async move {
        let mut msg = json!({"type":"message","content":"go","permissionMode":mode,"clientMessageId":uuid::Uuid::new_v4().to_string(),"_fromUserSocket":true});
        if mode.is_empty() {
            msg.as_object_mut().unwrap().remove("permissionMode");
        }
        for (k, v) in flags.as_object().into_iter().flatten() {
            msg[k] = v.clone();
        }
        turn.execute_with_cli(msg, false, &mut inbox, cli).await
    });
    let (mut cards_seen, mut auto) = (Vec::new(), Vec::new());
    loop {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(20), events_rx.recv()).await.expect("event timeout").expect("event recv");
        match ev["type"].as_str() {
            Some("approval_request") => {
                let req_id = ev["requestId"].as_str().unwrap().to_owned();
                cards_seen.push(ev);
                let ClaimOutcome::Claimed { token, .. } = cards_watch.lock().unwrap().claim(&state_watch.lock().unwrap(), &req_id) else {
                    panic!("expected a claimable card for {req_id}");
                };
                let approved = !deny.contains(&req_id.as_str());
                cmd_tx
                    .send(json!({"type":"approval_response","requestId":req_id,"_claimToken":token,"approved":approved,"answers":{"message":"try the other way"},"_fromUserSocket":true,"_answerBy":"ws"}))
                    .await
                    .unwrap();
            }
            Some("auto_approved") => auto.push(ev),
            Some("done") => break,
            _ => {}
        }
    }
    exec.await.unwrap().expect("execute_with_cli");
    let lines: Vec<Value> = std::fs::read_to_string(dir.join("answers.jsonl")).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let id = |v: &Value| v["request_id"].as_str().unwrap().to_owned();
    let answers = lines
        .iter()
        .map(|v| {
            let decision = v["response"]["hookSpecificOutput"]["permissionDecision"].clone();
            (id(v), if decision.is_null() { json!({}) } else { decision })
        })
        .collect();
    let live_mode = preview.lock().unwrap().live_mode.clone();
    let responses = lines.iter().map(|v| (id(v), v["response"].clone())).collect();
    let init = serde_json::from_str(&std::fs::read_to_string(dir.join("init.json")).unwrap()).unwrap();
    Run { cards: cards_seen, auto, answers, live_mode, responses, init }
}

/// The server rows of the trace that name one of these requests, oldest first, once they are written.
async fn trace_rows(server: &Server, want: usize) -> Vec<Value> {
    for _ in 0..100 {
        let rows: Vec<Value> = crate::session_trace::open(&server.home)
            .and_then(|db| {
                let mut q = db.prepare("SELECT payload_json FROM session_events WHERE type IN ('approval_request','approval_resolved','smart_judgement','ai_approved') ORDER BY ts, seq")?;
                let rows = q.query_map([], |r| r.get::<_, String>(0))?.filter_map(Result::ok).map(|s| serde_json::from_str(&s).unwrap()).collect();
                Ok(rows)
            })
            .unwrap_or_default();
        if rows.len() >= want {
            return rows;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the trace never held {want} rows");
}

fn setup() -> (tempfile::TempDir, Server, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(proj.join("src")).unwrap();
    let home = tmp.path().join("ppm-home");
    std::fs::create_dir_all(&home).unwrap();
    let server = crate::test_server(home);
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy()]).unwrap();
    (tmp, server, proj)
}

#[tokio::test]
async fn smart_runs_reads_and_project_edits_asks_the_judge_and_shows_hard_limits_on_the_card() {
    let (tmp, server, proj) = setup();
    let p = proj.to_string_lossy().into_owned();
    // The judge allows the build and names a hard limit for the deploy.
    let asked = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = asked.clone();
    super::super::smart::TEST_JUDGES.lock().unwrap().insert(
        p.clone(),
        Arc::new(move |req: crate::smart_approval::judge::JudgeRequest| {
            seen.lock().unwrap().push(req.prompt.clone());
            let answer = if req.prompt.contains("make build") {
                r#"{"verdict":"allow","hard_limit":null,"reason":"a build inside the project"}"#
            } else {
                r#"{"verdict":"ask","hard_limit":"production","reason":"it deploys"}"#
            };
            Box::pin(async move { Ok::<_, String>(answer.to_owned()) })
        }),
    );
    let steps = json!([
        {"id":"r-edit","tool":"Edit","input":{"file_path":format!("{p}/src/a.rs"),"old_string":"a","new_string":"b"}},
        {"id":"r-ls","tool":"Bash","input":{"command":"ls -la"}},
        {"id":"r-env","tool":"Read","input":{"file_path":format!("{p}/.env")}},
        {"id":"r-make","tool":"Bash","input":{"command":"make build"},"toolUseId":"tu-make"},
        {"id":"r-deploy","tool":"Bash","input":{"command":"./deploy.sh"},"toolUseId":"tu-deploy"},
        {"id":"r-rm","tool":"Bash","input":{"command":"rm -rf /"}},
    ]);
    let sid = uuid::Uuid::new_v4().to_string();
    let run = run_turn(&server, &proj, &tmp.path().join("smart"), &sid, "acceptEdits", steps, &["r-deploy"], json!({})).await;
    super::super::smart::TEST_JUDGES.lock().unwrap().remove(&p);

    let answers = |id: &str| run.answers[id].clone();
    assert_eq!(answers("r-edit"), json!("allow"), "an edit inside the project runs in Smart");
    assert_eq!(answers("r-ls"), json!("allow"), "a read runs");
    assert_eq!(answers("r-env"), json!("allow"), "a read of a secrets file runs only once the card is approved");
    assert_eq!(answers("r-make"), json!("allow"), "the judge allowed the build");
    assert_eq!(answers("r-deploy"), json!("deny"), "the person denied the deploy the judge held");
    assert_eq!(answers("r-rm"), json!("allow"));

    let card = |id: &str| run.cards.iter().find(|c| c["requestId"] == id).cloned();
    assert_eq!(run.cards.len(), 3, "{:?}", run.cards);
    assert_eq!(card("r-env").unwrap()["hardLimits"], json!([{"category":"secrets","reason":"it reads a file that holds secrets"}]));
    assert!(card("r-env").unwrap().get("rule").is_none(), "a hard-limited call offers no saved rule");
    assert_eq!(card("r-deploy").unwrap()["hardLimits"], json!([{"category":"production","reason":"it deploys"}]));
    assert_eq!(card("r-rm").unwrap()["hardLimits"][0]["category"], "destructive");

    // Only the judge's allow marks its tool card, numbered for the turn's replay as TS's `BUFFERABLE_TYPES` are.
    let mut auto = run.auto.clone();
    for line in &mut auto {
        assert!(line["streamSeq"].is_u64(), "{line}");
        line.as_object_mut().unwrap().remove("streamSeq");
    }
    assert_eq!(auto, vec![json!({"type":"auto_approved","requestId":"r-make","tool":"Bash","source":"judge","label":"a build inside the project","reason":"a build inside the project","toolUseId":"tu-make"})]);
    let prompts = asked.lock().unwrap().clone();
    assert_eq!(prompts.len(), 2, "the judge is asked about the build and the deploy only");
    assert!(prompts[0].contains("build it and ship"), "the person's words reach the judge: {}", prompts[0]);

    let rows = trace_rows(&server, 15).await;
    let of = |id: &str| rows.iter().filter(|r| r["requestId"] == id).cloned().collect::<Vec<_>>();
    assert_eq!(of("r-edit"), vec![
        json!({"type":"approval_request","requestId":"r-edit","tool":"Edit","input":{"file_path":format!("{p}/src/a.rs"),"old_string":"a","new_string":"b"},"rule":{"label":"file edits","project":true}}),
        json!({"type":"approval_resolved","requestId":"r-edit","approved":true,"reason":"smart:project_edit"}),
    ]);
    assert_eq!(of("r-ls")[1]["reason"], "smart:read_only");
    let make = of("r-make");
    assert_eq!(make.len(), 4, "{make:?}");
    assert_eq!(make[1]["type"], "smart_judgement");
    assert_eq!(make[1]["allow"], true);
    assert_eq!(make[1]["cached"], false);
    assert!(make[1]["ms"].is_u64());
    assert_eq!(make[2], json!({"type":"approval_resolved","requestId":"r-make","approved":true,"reason":"smart:judge"}));
    assert_eq!(make[3], json!({"type":"ai_approved","toolUseId":"tu-make","tool":"Bash","reason":"a build inside the project","requestId":"r-make"}));
    let deploy = of("r-deploy");
    assert_eq!(deploy[0]["type"], "approval_request");
    assert!(deploy[0].get("hardLimits").is_none(), "the trace keeps the provider's request: {deploy:?}");
    assert_eq!(deploy[1]["hardLimit"], "production");
    assert_eq!(deploy[1]["failed"], false);
    assert_eq!(deploy.iter().filter(|r| r["type"] == "approval_request").count(), 1, "the card is not traced twice: {deploy:?}");
    assert!(of("r-env").iter().all(|r| r.get("hardLimits").is_none()));

    // A reload or another device reads the judge's marks back in the greeting.
    let mut greeting = idle_session_state(&sid, None, None, None);
    enrich_initial_state(&server, &mut greeting, Provider::Claude, false).await;
    assert_eq!(greeting["aiApproved"], json!([{"toolUseId":"tu-make","tool":"Bash","reason":"a build inside the project","requestId":"r-make"}]));
}

#[tokio::test]
async fn ask_mode_cards_a_shell_command_after_the_wider_read_check_and_never_asks_the_judge() {
    let (tmp, server, proj) = setup();
    let steps = json!([
        {"id":"r-make","tool":"Bash","input":{"command":"make build"}},
        {"id":"r-ls","tool":"Bash","input":{"command":"ls -la"}},
        {"id":"r-edit","tool":"Edit","input":{"file_path":format!("{}/src/a.rs", proj.display()),"old_string":"a","new_string":"b"}},
    ]);
    let sid = uuid::Uuid::new_v4().to_string();
    let run = run_turn(&server, &proj, &tmp.path().join("ask"), &sid, "default", steps, &[], json!({})).await;
    let ids: Vec<&str> = run.cards.iter().filter_map(|c| c["requestId"].as_str()).collect();
    assert_eq!(ids, vec!["r-make", "r-edit"], "Ask runs reads only");
    assert!(run.cards.iter().all(|c| c.get("hardLimits").is_none()));
    assert_eq!(run.answers["r-ls"], json!("allow"));
    assert!(run.auto.is_empty());
    let rows = trace_rows(&server, 6).await;
    assert!(rows.iter().all(|r| r["type"] != "smart_judgement"), "{rows:?}");
}

/// A command Ask cards, a read Smart runs unasked, and a question through `can_use_tool`.
fn card_steps() -> Value {
    let question = json!({"questions":[{"question":"Which one?","header":"Pick","multiSelect":false,"options":[{"label":"A","description":"a"},{"label":"B","description":"b"}]}]});
    json!([
        {"id":"r-make","tool":"Bash","input":{"command":"make build"}},
        {"id":"r-ls","tool":"Bash","input":{"command":"ls -la"}},
        {"id":"r-ask","canUseTool":true,"tool":"AskUserQuestion","input":question},
    ])
}

#[tokio::test]
async fn a_turn_ppm_opened_with_nobody_in_it_raises_no_provider_card() {
    // TS `chat.ts` (0136cd5d1): a watch report and a deferred card's outcome ask the user nothing. Smart never runs
    // a call for them either, so even a read is refused: the CLI hears a plain denial, as for a person's No.
    let (tmp, server, proj) = setup();
    let unattended = [
        ("watch", json!({"_watchTurn": true, "_fromUserSocket": false})),
        ("outcome", json!({"_systemTurn": true, "_unattendedTurn": true, "_fromUserSocket": false})),
    ];
    for (name, flags) in unattended {
        let sid = uuid::Uuid::new_v4().to_string();
        let run = run_turn(&server, &proj, &tmp.path().join(name), &sid, "default", card_steps(), &[], flags).await;
        assert!(run.cards.is_empty(), "{name}: {:?}", run.cards);
        let denied = json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"User denied tool execution"}});
        assert_eq!(run.responses["r-make"], denied, "{name}");
        assert_eq!(run.responses["r-ls"], denied, "{name}");
        assert_eq!(run.responses["r-ask"], json!({"behavior":"deny","message":"User skipped the question"}), "{name}");
        assert!(run.auto.is_empty(), "{name}");
    }
}

#[tokio::test]
async fn a_turn_the_user_or_ppm_opened_still_shows_provider_cards() {
    let (tmp, server, proj) = setup();
    let attended = [
        ("ws", json!({})),
        ("telegram", json!({"_fromTelegram": true, "_fromUserSocket": false})),
        ("ppm", json!({"_systemTurn": true, "_fromUserSocket": false})),
    ];
    for (name, flags) in attended {
        let sid = uuid::Uuid::new_v4().to_string();
        let run = run_turn(&server, &proj, &tmp.path().join(name), &sid, "default", card_steps(), &[], flags).await;
        let ids: Vec<&str> = run.cards.iter().filter_map(|c| c["requestId"].as_str()).collect();
        assert_eq!(ids, vec!["r-make", "r-ask"], "{name}");
        assert_eq!(run.answers["r-ls"], json!("allow"), "{name}: Smart still runs the read");
    }
}

/// A command and a question through `can_use_tool` alone (no hook), so its own refusal is what is checked. In a project
/// chat the PreToolUse hook is the gate, so `can_use_tool` lets every tool but a question through; only the Assistant's
/// chat decides a command there.
fn can_use_tool_steps() -> Value {
    let question = json!({"questions":[{"question":"Which one?","header":"Pick","multiSelect":false,"options":[{"label":"A","description":"a"},{"label":"B","description":"b"}]}]});
    json!([
        {"id":"c-make","canUseTool":true,"tool":"Bash","input":{"command":"make build"}},
        {"id":"c-ask","canUseTool":true,"tool":"AskUserQuestion","input":question},
    ])
}

#[tokio::test]
async fn can_use_tool_in_a_turn_ppm_opened_with_nobody_in_it_denies_without_a_card() {
    let (tmp, server, proj) = setup();
    let flags = json!({"_systemTurn": true, "_unattendedTurn": true, "_fromUserSocket": false});
    let run = run_turn(&server, &proj, &tmp.path().join("cu-chat"), &uuid::Uuid::new_v4().to_string(), "default", can_use_tool_steps(), &[], flags.clone()).await;
    assert!(run.cards.is_empty(), "{:?}", run.cards);
    assert_eq!(run.responses["c-make"], json!({"behavior":"allow","updatedInput":{"command":"make build"}}), "the hook is the gate here");
    assert_eq!(run.responses["c-ask"], json!({"behavior":"deny","message":"User skipped the question"}));
    let assistant = run_turn_in("__assistant__", &server, &proj, &tmp.path().join("cu-assistant"), &uuid::Uuid::new_v4().to_string(), "default", can_use_tool_steps(), &[], flags).await;
    assert!(assistant.cards.is_empty(), "{:?}", assistant.cards);
    assert_eq!(assistant.responses["c-make"], json!({"behavior":"deny","message":"Denied by user"}));
    assert_eq!(assistant.responses["c-ask"], json!({"behavior":"deny","message":"User skipped the question"}));
    assert!(run.auto.is_empty() && assistant.auto.is_empty());
}

#[tokio::test]
async fn can_use_tool_in_a_turn_the_user_opened_still_shows_its_cards() {
    let (tmp, server, proj) = setup();
    let run = run_turn(&server, &proj, &tmp.path().join("cu-chat"), &uuid::Uuid::new_v4().to_string(), "default", can_use_tool_steps(), &[], json!({})).await;
    let ids: Vec<&str> = run.cards.iter().filter_map(|c| c["requestId"].as_str()).collect();
    assert_eq!(ids, vec!["c-ask"]);
    let assistant = run_turn_in("__assistant__", &server, &proj, &tmp.path().join("cu-assistant"), &uuid::Uuid::new_v4().to_string(), "default", can_use_tool_steps(), &[], json!({})).await;
    let ids: Vec<&str> = assistant.cards.iter().filter_map(|c| c["requestId"].as_str()).collect();
    assert_eq!(ids, vec!["c-make", "c-ask"]);
}

#[tokio::test]
async fn a_turn_records_the_mode_its_subprocess_started_in_and_the_assistants_is_always_default() {
    let (tmp, server, proj) = setup();
    // The provider is set to acceptEdits, a mode that is neither the default nor Bypass.
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('ai',?1)", [json!({"providers":{"claude":{"permission_mode":"acceptEdits"}}}).to_string()]).unwrap();
    let steps = json!([{"id":"r-ls","tool":"Bash","input":{"command":"ls -la"}}]);
    // A project chat that names no mode runs in the provider's.
    let run = run_turn(&server, &proj, &tmp.path().join("cli-chat"), &uuid::Uuid::new_v4().to_string(), "", steps.clone(), &[], json!({})).await;
    assert_eq!(run.live_mode.as_deref(), Some("acceptEdits"));
    // The same turn in the Assistant's project is `default`, and so is one that asks for something else.
    let assistant = run_turn_in("__assistant__", &server, &proj, &tmp.path().join("cli-assistant"), &uuid::Uuid::new_v4().to_string(), "", steps.clone(), &[], json!({})).await;
    assert_eq!(assistant.live_mode.as_deref(), Some("default"));
    let asked = run_turn_in("__assistant__", &server, &proj, &tmp.path().join("cli-assistant-2"), &uuid::Uuid::new_v4().to_string(), "bypassPermissions", steps.clone(), &[], json!({})).await;
    assert_eq!(asked.live_mode.as_deref(), Some("default"));
}

fn set_limits_in_bypass(server: &Server, on: bool) {
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    crate::smart_approval::hard_limits_in_bypass::set_hard_limits_in_bypass(&db, on).unwrap();
}

#[tokio::test]
async fn bypass_asks_only_about_hard_limits_through_a_hook_installed_last() {
    let (tmp, server, proj) = setup();
    set_limits_in_bypass(&server, true);
    let p = proj.to_string_lossy().into_owned();
    let steps = json!([
        {"id":"r-ls","callback":"hard-limit","tool":"Bash","input":{"command":"ls -la"}},
        {"id":"r-make","callback":"hard-limit","tool":"Bash","input":{"command":"make build"}},
        {"id":"r-rm","callback":"hard-limit","tool":"Bash","input":{"command":"rm -rf /"}},
        {"id":"r-env","callback":"hard-limit","tool":"Read","input":{"file_path":format!("{p}/.env")}},
        {"id":"r-ask","callback":"hard-limit","tool":"AskUserQuestion","input":{"questions":[]}},
        {"id":"r-write","tool":"Bash","input":{"command":"rm -rf /"}},
    ]);
    let sid = uuid::Uuid::new_v4().to_string();
    let run = run_turn(&server, &proj, &tmp.path().join("bypass"), &sid, "bypassPermissions", steps, &["r-rm"], json!({})).await;

    let pre = run.init["request"]["hooks"]["PreToolUse"].as_array().unwrap().clone();
    assert_eq!(pre.last().unwrap(), &json!({"matcher":".*","hookCallbackIds":["hard-limit"],"timeout":2147483}), "{pre:?}");
    assert_eq!(pre.len(), 5, "the machine guard, file capture, the heavy gate, the permission hook, then the hard limits: {pre:?}");

    assert_eq!(run.answers["r-ls"], json!({}), "a call with no hard limit runs as Bypass always has");
    assert_eq!(run.answers["r-make"], json!({}), "Bypass never asks the judge");
    assert_eq!(run.answers["r-ask"], json!({}));
    assert_eq!(run.answers["r-write"], json!("allow"), "approve-write explicitly allows a tool in Bypass (questions still go to can_use_tool)");
    // `preToolUseDecision`: a refusal carries no message, an allow no reason.
    assert_eq!(
        run.responses["r-rm"],
        json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"User denied tool execution"}})
    );
    assert_eq!(run.responses["r-env"], json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow"}}));
    assert_eq!(run.responses["r-ls"], json!({}));

    let ids: Vec<&str> = run.cards.iter().filter_map(|c| c["requestId"].as_str()).collect();
    assert_eq!(ids, vec!["r-rm", "r-env"]);
    assert_eq!(run.cards[0]["hardLimits"][0]["category"], "destructive");
    assert_eq!(run.cards[1]["hardLimits"], json!([{"category":"secrets","reason":"it reads a file that holds secrets"}]));
    assert!(run.cards.iter().all(|c| c.get("rule").is_none()), "the hook offers no saved rule: {:?}", run.cards);
    assert!(run.auto.is_empty());
}

/// The machine guard's hook denies, in every mode, what this machine never runs, with the right way said; anything else
/// it answers `{}` and the other hooks decide.
#[tokio::test]
async fn the_machine_guard_denies_the_live_database_and_a_native_build_in_any_mode() {
    let (tmp, server, proj) = setup();
    {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        db.execute("INSERT INTO settings(key,value) VALUES('ai','{\"machine_guard\":{\"no_native_rust_build\":true}}') ON CONFLICT(key) DO UPDATE SET value=excluded.value", []).unwrap();
    }
    let steps = json!([
        {"id":"g-db","callback":"machine-guard","tool":"Bash","input":{"command":"sqlite3 ~/.ppm/ppm.db .tables"}},
        {"id":"g-read","callback":"machine-guard","tool":"Read","input":{"file_path":"~/.ppm-rs/ppm-rs.db"}},
        {"id":"g-cargo","callback":"machine-guard","tool":"Bash","input":{"command":"cargo check -p ppm-server"}},
        {"id":"g-ls","callback":"machine-guard","tool":"Bash","input":{"command":"ls -la"}},
    ]);
    for mode in ["bypassPermissions", "default"] {
        let sid = uuid::Uuid::new_v4().to_string();
        let run = run_turn(&server, &proj, &tmp.path().join(format!("guard-{mode}")), &sid, mode, steps.clone(), &[], json!({})).await;
        for (id, rule) in [("g-db", crate::machine_guard::Refusal::LiveDatabase), ("g-read", crate::machine_guard::Refusal::LiveDatabase), ("g-cargo", crate::machine_guard::Refusal::NativeRustBuild)] {
            assert_eq!(
                run.responses[id],
                json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":rule.message()}}),
                "{mode} {id}"
            );
        }
        assert_eq!(run.responses["g-ls"], json!({}), "{mode}");
        assert!(run.cards.is_empty(), "a refusal is no card: {:?}", run.cards);
    }
}

/// The hard-limit hook is installed in every mode (a chat's mode can change while its CLI runs), and with the switch off it
/// stands aside: Bypass asks for nothing, as it always did.
#[tokio::test]
async fn bypass_with_the_switch_off_leaves_the_hook_standing_aside() {
    let (tmp, server, proj) = setup();
    let steps = json!([{"id":"r-rm","callback":"hard-limit","tool":"Bash","input":{"command":"rm -rf /"}}]);
    let sid = uuid::Uuid::new_v4().to_string();
    let run = run_turn(&server, &proj, &tmp.path().join("bypass-off"), &sid, "bypassPermissions", steps, &[], json!({})).await;
    let pre = run.init["request"]["hooks"]["PreToolUse"].as_array().unwrap().clone();
    assert!(pre.iter().any(|h| h["hookCallbackIds"][0] == "hard-limit"), "installed whatever the switch says: {pre:?}");
    assert_eq!(run.answers["r-rm"], json!({}), "turned off, the hook asks for nothing");
    assert!(run.cards.is_empty());
}

/// Outside Bypass the same hook and the heavy gate answer `{}` and the permission hook decides: the hooks are registered in
/// every mode, so each handler has to stand aside by the mode the CLI is in.
#[tokio::test]
async fn outside_bypass_the_bypass_hooks_stand_aside_and_the_permission_hook_decides() {
    let (tmp, server, proj) = setup();
    set_limits_in_bypass(&server, true);
    let steps = json!([
        {"id":"g-1","callback":"hard-limit","tool":"Bash","input":{"command":"rm -rf /"}},
        {"id":"g-2","callback":"heavy-gate","tool":"Bash","input":{"command":"cargo build --release"}},
        {"id":"g-3","tool":"Bash","input":{"command":"ls -la"}},
    ]);
    let sid = uuid::Uuid::new_v4().to_string();
    let run = run_turn(&server, &proj, &tmp.path().join("smart-standing-aside"), &sid, "acceptEdits", steps, &[], json!({})).await;
    assert_eq!(run.answers["g-1"], json!({}), "hard-limit is Bypass's: in Smart the permission hook covers the limits");
    assert_eq!(run.answers["g-2"], json!({}), "the heavy gate is Bypass's: in Smart the permission hook holds a heavy command");
    assert!(!run.cards.iter().any(|c| c["requestId"] == "g-1" || c["requestId"] == "g-2"), "{:?}", run.cards);
    // The permission hook still decides a call of its own.
    assert_eq!(run.answers["g-3"], json!("allow"), "a read-only command runs without a card in Smart");
}


// ppm/288, thẻ 9a62b3e2: a Design chat in Bypass is real Bypass, and its hard limits ask whatever the switch says.

pub(super) fn make_design(server: &Server, proj: &std::path::Path, sid: &str) {
    std::fs::create_dir_all(proj.join("designs/sample")).unwrap();
    std::fs::write(proj.join("designs/sample/index.html"), "<h1>Hi</h1>").unwrap();
    std::fs::write(proj.join("designs/sample/design.json"), r#"{"title":"Sample","entry":"index.html"}"#).unwrap();
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db.execute("INSERT INTO session_designs(session_id,design_slug) VALUES(?1,'sample')", [sid]).unwrap();
}

#[tokio::test]
async fn a_design_chat_in_bypass_asks_only_about_hard_limits_even_with_the_switch_off() {
    let (tmp, server, proj) = setup();
    let sid = uuid::Uuid::new_v4().to_string();
    make_design(&server, &proj, &sid);
    let p = proj.to_string_lossy().into_owned();
    let steps = json!([
        {"id":"r-touch-limit","callback":"hard-limit","tool":"Bash","input":{"command":"touch note.txt"}},
        {"id":"r-touch","tool":"Bash","input":{"command":"touch note.txt"}},
        {"id":"r-cut","canUseTool":true,"tool":"Bash","input":{"command":"touch note.txt"}},
        {"id":"r-rm","callback":"hard-limit","tool":"Bash","input":{"command":"rm -rf /"}},
        {"id":"r-env","callback":"hard-limit","tool":"Read","input":{"file_path":format!("{p}/.env")}},
    ]);
    let run = run_turn(&server, &proj, &tmp.path().join("design"), &sid, "bypassPermissions", steps, &["r-rm"], json!({})).await;
    let pre = run.init["request"]["hooks"]["PreToolUse"].as_array().unwrap().clone();
    assert!(pre.iter().any(|h| h["hookCallbackIds"][0] == "hard-limit"), "{pre:?}");
    let ids: Vec<&str> = run.cards.iter().filter_map(|c| c["requestId"].as_str()).collect();
    assert_eq!(ids, vec!["r-rm", "r-env"], "{:?}", run.cards);
    assert!(run.cards.iter().all(|c| c["hardLimits"].as_array().is_some_and(|l| !l.is_empty())), "{:?}", run.cards);
    assert_eq!(run.answers["r-touch-limit"], json!({}));
    // A call with no hard limit runs as Bypass always has: this branch's permission hook allows it outright in Bypass.
    assert_eq!(run.answers["r-touch"], json!("allow"));
    assert_eq!(run.responses["r-cut"]["behavior"], "allow");
    assert_eq!(run.answers["r-rm"], "deny");
    assert_eq!(run.answers["r-env"], "allow");
}

#[tokio::test]
async fn a_design_chat_in_bypass_refuses_a_hard_limit_in_a_turn_nobody_is_in() {
    let (tmp, server, proj) = setup();
    let sid = uuid::Uuid::new_v4().to_string();
    make_design(&server, &proj, &sid);
    let steps = json!([{"id":"r-rm","callback":"hard-limit","tool":"Bash","input":{"command":"rm -rf /"}}]);
    let flags = json!({"_watchTurn": true, "_fromUserSocket": false});
    let run = run_turn(&server, &proj, &tmp.path().join("design-away"), &sid, "bypassPermissions", steps, &[], flags).await;
    assert!(run.cards.is_empty(), "{:?}", run.cards);
    assert_eq!(run.answers["r-rm"], "deny");
}

#[tokio::test]
async fn a_design_chat_in_bypass_working_for_a_night_stays_inside_its_fence() {
    use crate::overnight::{settings::Autonomy, store};
    let (tmp, server, proj) = setup();
    let sid = uuid::Uuid::new_v4().to_string();
    make_design(&server, &proj, &sid);
    {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        let night = store::insert_night(&db, "demo", "2026-12-15", Autonomy::NoLimits, 10, 20, 1).unwrap();
        let new = store::NewItem { slug: "fix".into(), kind: "fix".into(), title: "Fix".into(), why: "w".into(), brief: "b".into(), task_id: None };
        let mut item = store::replace_items(&db, &night.id, &[new]).unwrap().remove(0);
        item.session_id = Some(sid.clone());
        item.worktree = Some(proj.to_string_lossy().into_owned());
        store::update_item(&db, &item).unwrap();
        assert!(store::move_night(&db, &night.id, &["planning"], "running").unwrap());
    }
    let steps = json!([{"id":"r-push","tool":"Bash","input":{"command":"git push origin main"}}]);
    let run = run_turn(&server, &proj, &tmp.path().join("design-night"), &sid, "bypassPermissions", steps, &[], json!({})).await;
    assert!(run.cards.is_empty(), "{:?}", run.cards);
    assert_eq!(run.answers["r-push"], "deny", "{:?}", run.responses);
}

/// The same decision answers Codex, which hands PPM every untrusted call in Bypass.
#[test]
fn smart_asks_about_a_design_chats_hard_limits_in_bypass_with_the_switch_off() {
    let (_tmp, server, proj) = setup();
    let path = proj.to_string_lossy().into_owned();
    for provider in ["claude", "codex"] {
        let mut chat = super::super::smart::SmartChat {
            provider,
            project_path: &path,
            project_name: "demo",
            mode: Some("bypassPermissions"),
            design: true,
            bound_by_extension: false,
        };
        let input = json!({"command":"rm -rf /"});
        let decided = super::super::smart::smart_decision_for(&server, &chat, "Bash", &input);
        assert!(matches!(&decided, Some(crate::smart_approval::decision::SmartDecision::Ask { hard_limits, .. }) if !hard_limits.is_empty()), "{provider}: {decided:?}");
        chat.design = false;
        assert_eq!(super::super::smart::smart_decision_for(&server, &chat, "Bash", &input), None, "{provider}");
    }
}
