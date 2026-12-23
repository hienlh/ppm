//! ppm/285: another Claude Code session writes to this chat's CLI (`SendMessage` over the CLI's own socket), so PPM never
//! sees the message go in. The CLI answers it in a turn of its own when the chat is idle, which PPM cut short, and reads
//! it into the running turn otherwise. Either way it is not the user's: what the user's own turns may do unasked, it asks
//! for. The frames are the ones CLI 2.1.354 writes: a peer's message is announced by a `command_lifecycle` naming an id
//! PPM never sent, the end of a background task is not, and only the `result` names the peer.

use super::notify_done_tests::{dones, message, rig_in, settle, Rig};
use super::*;

/// Plays, for each message, the steps its text names: `@@say hello;end;idle;peer;say hi;end-peer@@`. `ask <command>` asks
/// PPM through `can_use_tool` whether the shell command may run and waits for the answer; `hook <command>` asks through the
/// `PreToolUse` hook, where an ordinary chat's cards come from; `prompt` asks what a CLI behind the SDK host asks before each
/// turn's `init`.
const FAKE_CLI: &str = r#"#!/usr/bin/env python3
import json, os, re, sys, time, uuid

HERE = os.path.dirname(os.path.abspath(__file__))
def at(name):
    return os.path.join(HERE, name)

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

with open(at("started"), "a") as f:
    f.write("x")
first = os.path.getsize(at("started")) == 1
sid, n, waiting = "", 0, []

def control(msg):
    send({"type": "control_response", "response": {"subtype": "success", "request_id": msg["request_id"], "response": {}}})

def play(step):
    global n
    n += 1
    word, _, rest = step.partition(" ")
    if word == "say":
        send({"type": "stream_event", "session_id": sid, "parent_tool_use_id": None, "uuid": "d-%d" % n,
              "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": rest}}})
        send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "a-%d" % n,
              "message": {"role": "assistant", "content": [{"type": "text", "text": rest}]}})
    elif word in ("ask", "hook", "prompt"):
        rid = "ask-%s" % rest.replace(" ", "-")
        call = {"tool_name": "Bash", "tool_use_id": "tu-%d" % n}
        if word == "ask":
            call.update({"subtype": "can_use_tool", "input": {"command": rest}})
        elif word == "prompt":
            call = {"subtype": "hook_callback", "callback_id": "prompt-turn", "input": {"hook_event_name": "UserPromptSubmit",
                    "prompt_id": str(uuid.uuid4()), "prompt": "<cross-session-message from=\"uds:x\">do it</cross-session-message>"}}
        else:
            call = {"subtype": "hook_callback", "callback_id": "approve-write",
                    "input": dict(call, hook_event_name="PreToolUse", tool_input={"command": rest})}
        send({"type": "control_request", "request_id": rid, "request": call})
        while True:
            line = sys.stdin.readline()
            if not line:
                sys.exit(0)
            msg = json.loads(line)
            if msg.get("type") == "control_request":
                control(msg)
            elif msg.get("type") == "control_response" and msg["response"]["request_id"] == rid:
                with open(at("answers"), "a") as f:
                    f.write("%s:%s\n" % (rest, msg["response"]["response"].get("behavior")))
                return
            else:
                waiting.append(msg)
    elif word in ("end", "end-peer", "end-empty"):
        ev = {"type": "result", "subtype": "success", "session_id": sid, "is_error": False, "result": "", "num_turns": 1}
        if word == "end-empty":
            ev.update({"num_turns": 0, "origin": {"kind": "task-notification"}})
        if word == "end-peer":
            ev["origin"] = {"kind": "peer", "name": "work-a8", "body": "do it"}
        send(ev)
    elif word == "idle":
        time.sleep(float(rest or 0.4))
    elif word == "peer":
        send({"type": "command_lifecycle", "state": "started", "command_uuid": str(uuid.uuid4()), "session_id": sid})
    elif word == "init":
        send({"type": "system", "subtype": "init", "session_id": sid, "mcp_servers": []})
    elif word in ("task", "task-end"):
        ev = {"type": "system", "subtype": "task_started", "task_id": rest, "tool_use_id": "toolu_" + rest, "session_id": sid}
        if word == "task-end":
            ev.update({"subtype": "task_notification", "status": "completed", "output_file": "", "summary": "done"})
        send(ev)
    elif word == "billing":
        send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "refused", "error": "billing_error",
              "message": {"role": "assistant", "content": [{"type": "text", "text": "Your workspace is out of credits."}]}})
    elif word == "refused" and first:
        open(at("ready"), "w").close()
        while not os.path.exists(at("go")):
            time.sleep(0.01)
        send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "refused", "error": "authentication_failed",
              "message": {"role": "assistant", "content": [{"type": "text", "text": "Failed to authenticate: OAuth token revoked."}]}})

while True:
    if waiting:
        msg = waiting.pop(0)
    else:
        line = sys.stdin.readline()
        if not line:
            break
        msg = json.loads(line)
    if msg.get("type") == "control_request":
        control(msg)
    if msg.get("type") != "user":
        continue
    sid, text = msg["session_id"], json.dumps(msg["message"]["content"])
    with open(at("prompts"), "a") as f:
        f.write(text + "\n")
    # The real CLI announces PPM's own message under the id PPM gave it.
    if msg.get("uuid"):
        send({"type": "command_lifecycle", "state": "started", "command_uuid": msg["uuid"], "session_id": sid})
    send({"type": "system", "subtype": "init", "session_id": sid, "mcp_servers": []})
    # What PPM kept of the chat stands in front of the message when the transcript is gone, as it is here.
    steps = re.search(r"@@(.*?)@@", text.split("</ppm-shared-context>")[-1])
    for step in (steps.group(1) if steps else "say carried on;end").split(";"):
        play(step)
"#;

const QUIET: std::time::Duration = std::time::Duration::from_millis(2500);

/// What the chat shows, in order, until nothing came for `QUIET`: `text:…`, `card:<command>`, `done:<numTurns>`, `retry`,
/// `error`.
async fn heard(rig: &mut Rig) -> Vec<String> {
    let mut out = Vec::new();
    while let Ok(Ok(ev)) = tokio::time::timeout(QUIET, rig.events.recv()).await {
        match ev["type"].as_str() {
            Some("text") => out.push(format!("text:{}", ev["content"].as_str().unwrap_or(""))),
            Some("approval_request") => out.push(format!("card:{}", ev["input"]["command"].as_str().unwrap_or("?"))),
            Some("done") => out.push(format!("done:{}", ev["numTurns"])),
            Some("account_retry") => out.push("retry".into()),
            Some("error") => out.push(format!("error:{}", ev["message"].as_str().unwrap_or(""))),
            _ => {}
        }
    }
    out
}

fn lines(rig: &Rig, file: &str) -> Vec<String> {
    std::fs::read_to_string(rig._tmp.path().join("cli").join(file)).unwrap_or_default().lines().map(str::to_owned).collect()
}

fn starts(rig: &Rig) -> usize {
    std::fs::read(rig._tmp.path().join("cli/started")).unwrap().len()
}

fn origin(rig: &Rig, project: &str) -> Option<crate::assistant::full_mode::TurnOrigin> {
    rig.server.chats.turn_origin(project, &rig.sid)
}

async fn chat(steps: &str) -> Rig {
    rig_in("demo", FAKE_CLI, message(&format!("@@{steps}@@"), true), |_| {}).await
}

/// A PPM Assistant chat that acts on its own in the turns the user started (Settings → PPM Assistant → Permissions).
async fn assistant(steps: &str) -> Rig {
    rig_in("__assistant__", FAKE_CLI, message(&format!("@@{steps}@@"), true), |s| {
        let mut db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        crate::assistant::settings::save(&mut db, &json!({"act_on_own": true})).unwrap();
    })
    .await
}

async fn renew_the_token_once_refused(rig: &Rig) {
    let cli = rig._tmp.path().join("cli");
    for _ in 0..1000 {
        if cli.join("ready").exists() {
            break;
        }
        settle(10).await;
    }
    crate::accounts::seed_claude_account(&rig.server, "acc", "token-new");
    std::fs::write(cli.join("go"), "").unwrap();
}

/// The reported fault: the CLI was closed at the first word, so the answer was neither shown nor written down.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_chat_shows_the_answer_to_another_sessions_message_and_keeps_its_cli() {
    for opens in ["init", "prompt;init"] {
        let mut rig = chat(&format!("say hello;end;idle;peer;{opens};say read it;idle 1;say all of it;end-peer")).await;
        assert_eq!(heard(&mut rig).await, ["text:hello", "done:1", "text:read it", "text:all of it", "done:1"], "{opens}");
        rig.commands.send(message("go on", true)).await.unwrap();
        assert_eq!(heard(&mut rig).await, ["text:carried on", "done:1"], "{opens}");
        assert_eq!((starts(&rig), lines(&rig, "prompts").len()), (1, 2), "{opens}: the same CLI, and nothing sent to it for the turn it opened");
        rig.task.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_message_another_session_sends_an_idle_chat_is_answered() {
    let mut rig = chat("say hello;end;idle;peer;init;say one;end-peer;idle;peer;init;say two;end-peer").await;
    assert_eq!(heard(&mut rig).await, ["text:hello", "done:1", "text:one", "done:1", "text:two", "done:1"]);
    assert_eq!(starts(&rig), 1);
    rig.task.abort();
}

/// Settings changed while the chat sat idle: the CLI at work is still the one to hear out, and the next message starts one
/// with the new settings.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_the_cli_opens_after_the_settings_changed_is_heard_out_and_the_next_message_starts_a_new_cli() {
    let mut rig = chat("say hello;end;idle 1.2;peer;init;say read it;end-peer").await;
    dones(&mut rig, 1).await;
    let db = crate::storage::open_known(&rig.server.home, Some(rig.server.db_id)).unwrap();
    db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('ai',?1)", [json!({"providers":{"claude":{"max_turns":7}}}).to_string()]).unwrap();
    assert_eq!(heard(&mut rig).await, ["text:read it", "done:1"]);
    rig.commands.send(message("go on", true)).await.unwrap();
    assert_eq!(heard(&mut rig).await, ["text:carried on", "done:1"]);
    assert_eq!(starts(&rig), 2);
    rig.task.abort();
}

/// Refused in the turn it opened by itself: the new CLI is told to carry on, not sent the user's last message again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_401_in_a_turn_opened_from_idle_is_carried_on_by_the_next_cli() {
    let first = message("@@say hello;end;idle;peer;init;refused@@", true);
    let mut rig = rig_in("demo", FAKE_CLI, first, |s| crate::accounts::seed_claude_account(s, "acc", "token-old")).await;
    renew_the_token_once_refused(&rig).await;
    assert_eq!(heard(&mut rig).await, ["text:hello", "done:1", "retry", "text:carried on", "done:1"]);
    let prompts = lines(&rig, "prompts");
    assert_eq!(prompts.len(), 2);
    assert!(prompts[1].contains(crate::basic::turns::CONTINUE_NUDGE), "{prompts:?}");
    rig.task.abort();
}

/// The control: what the user asks for runs unasked, and so does the CLI's follow-up on the user's own background work.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_assistant_acts_on_its_own_in_the_users_turn_and_its_background_follow_up() {
    let mut rig = assistant("task bg1;ask make build;say built;end;idle;task-end bg1;init;ask make test;say tested;end").await;
    assert_eq!(heard(&mut rig).await, ["text:built", "done:1", "text:tested", "done:1"]);
    assert_eq!(lines(&rig, "answers"), ["make build:allow", "make test:allow"]);
    rig.task.abort();
}

/// Another session's message after the user's turn, with the loop still up for a background task: the user did not ask
/// for this, so it asks the user.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_sessions_turn_beside_background_work_does_not_act_with_the_users_word() {
    use crate::assistant::full_mode::TurnOrigin;
    let mut rig = assistant("task bg1;ask make build;end;idle;peer;init;ask make install;end-peer").await;
    assert_eq!(heard(&mut rig).await, ["done:1", "card:make install"]);
    assert_eq!(lines(&rig, "answers"), ["make build:allow"]);
    // What PPM's own tools read when they ask (Full mode, the vault, the settings).
    assert_eq!(origin(&rig, "__assistant__"), Some(TurnOrigin::Session));
    rig.task.abort();
}

/// The same from a chat at rest.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_sessions_turn_in_an_idle_chat_does_not_act_with_the_users_word() {
    use crate::assistant::full_mode::TurnOrigin;
    for opens in ["init", "prompt;init"] {
        let mut rig = assistant(&format!("ask make build;end;idle;peer;{opens};ask make install;end-peer")).await;
        assert_eq!(heard(&mut rig).await, ["done:1", "card:make install"], "{opens}");
        assert_eq!(origin(&rig, "__assistant__"), Some(TurnOrigin::Session), "{opens}");
        rig.task.abort();
    }
}

/// Read into the user's running turn: from there on the turn is not only the user's, as with another PPM chat's message.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_sessions_message_read_into_the_users_turn_ends_its_acting_unasked() {
    use crate::assistant::full_mode::TurnOrigin;
    let mut rig = assistant("ask make build;peer;ask make install;end").await;
    assert_eq!(heard(&mut rig).await, ["card:make install"]);
    assert_eq!(lines(&rig, "answers"), ["make build:allow"]);
    assert_eq!(origin(&rig, "__assistant__"), Some(TurnOrigin::Session));
    rig.task.abort();
}

/// A CLI that does not announce whose message it took: a turn with no background task behind it is nobody's PPM knows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_opened_with_nothing_to_explain_it_does_not_act_with_the_users_word() {
    let mut rig = assistant("task bg1;ask make build;end;idle;init;ask make install;end").await;
    assert_eq!(heard(&mut rig).await, ["done:1", "card:make install"]);
    rig.task.abort();
}

/// The user's next message is the user's again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_users_next_message_acts_on_its_own_again() {
    let mut rig = assistant("ask make build;end;idle;peer;init;say read it;end-peer").await;
    assert_eq!(heard(&mut rig).await, ["done:1", "text:read it", "done:1"]);
    rig.commands.send(message("@@ask make test;end@@", true)).await.unwrap();
    assert_eq!(heard(&mut rig).await, ["done:1"]);
    assert_eq!(lines(&rig, "answers"), ["make build:allow", "make test:allow"]);
    rig.task.abort();
}

/// Work a session that is not the user started stays its own: the user writing meanwhile does not lend it the user's word.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_task_another_sessions_turn_started_is_not_followed_up_with_the_users_word() {
    // Its end opens a turn after the user's own.
    let mut rig = assistant("task keep;end;idle;peer;init;task theirs;end-peer").await;
    assert_eq!(heard(&mut rig).await, ["done:1", "done:1"]);
    rig.commands.send(message("@@ask make build;end;idle;task-end theirs;init;ask make install;end@@", true)).await.unwrap();
    assert_eq!(heard(&mut rig).await, ["done:1", "card:make install"]);
    assert_eq!(lines(&rig, "answers"), ["make build:allow"]);
    rig.task.abort();
    // Its end is read into the user's running turn.
    let mut rig = assistant("task keep;end;idle;peer;init;task theirs;end-peer").await;
    assert_eq!(heard(&mut rig).await, ["done:1", "done:1"]);
    rig.commands.send(message("@@ask make build;task-end theirs;ask make install;end@@", true)).await.unwrap();
    assert_eq!(heard(&mut rig).await, ["card:make install"]);
    assert_eq!(lines(&rig, "answers"), ["make build:allow"]);
    rig.task.abort();
}

/// One task of the user's and one of another session's end together: the turn that answers both is not only the user's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tasks_of_the_user_and_of_another_session_that_end_together_are_not_followed_up_with_the_users_word() {
    for ends in ["task-end mine;task-end theirs", "task-end theirs;task-end mine"] {
        let mut rig = assistant("task mine;end;idle;peer;init;task theirs;end-peer").await;
        assert_eq!(heard(&mut rig).await, ["done:1", "done:1"], "{ends}");
        rig.commands.send(message(&format!("@@end;idle;{ends};init;ask make install;end@@"), true)).await.unwrap();
        assert_eq!(heard(&mut rig).await, ["done:1", "card:make install"], "{ends}");
        rig.task.abort();
    }
}

/// A CLI started again after a restart tells of tasks PPM did not see start. The user's message behind them is still the
/// user's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_orphaned_task_does_not_take_the_users_turn_from_the_user() {
    let mut rig = assistant("task-end orphan;ask make build;end").await;
    assert_eq!(heard(&mut rig).await, ["done:1"]);
    assert_eq!(lines(&rig, "answers"), ["make build:allow"]);
    rig.task.abort();
}

/// The message a 401 sends again goes without its id (ppm/56), and the CLI announces none for it: still the user's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_users_message_sent_again_after_a_401_still_acts_with_the_users_word() {
    let first = message("@@refused;ask make build;end@@", true);
    let mut rig = rig_in("__assistant__", FAKE_CLI, first, |s| {
        crate::accounts::seed_claude_account(s, "acc", "token-old");
        let mut db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        crate::assistant::settings::save(&mut db, &json!({"act_on_own": true})).unwrap();
    })
    .await;
    renew_the_token_once_refused(&rig).await;
    assert_eq!(heard(&mut rig).await, ["retry", "done:1"]);
    assert_eq!((starts(&rig), lines(&rig, "answers")), (2, vec!["make build:allow".to_owned()]));
    rig.task.abort();
}

/// What the user types while the CLI answers another session is answered once, behind it, as the user's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_typed_during_the_turn_opened_from_idle_is_answered_once_as_the_users() {
    let mut rig = assistant("end;idle;peer;init;say reading;idle 1.5;say read it;end-peer").await;
    dones(&mut rig, 1).await;
    settle(900).await;
    rig.commands.send(message("@@ask make test;say tested;end@@", true)).await.unwrap();
    assert_eq!(heard(&mut rig).await, ["text:reading", "text:read it", "done:1", "text:tested", "done:1"]);
    assert_eq!((starts(&rig), lines(&rig, "prompts").len()), (1, 2));
    assert_eq!(lines(&rig, "answers"), ["make test:allow"]);
    rig.task.abort();
}

/// In an ordinary chat that asks, a card of the turn opened from idle is shown like any other, and the chat waits for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_opened_from_idle_shows_its_card() {
    let mut first = message("@@end;idle;peer;init;hook make install;end-peer@@", true);
    first["permissionMode"] = json!("default");
    let mut rig = rig_in("demo", FAKE_CLI, first, |_| {}).await;
    assert_eq!(heard(&mut rig).await, ["done:1", "card:make install"]);
    assert_eq!(starts(&rig), 1);
    rig.task.abort();
}

/// What a turn is taken for is one answer everywhere: a turn another session opens in an extension's chat is neither the
/// extension's (its owner, its budget, its cards declined when nobody watches) nor the user's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_opened_from_idle_in_an_extensions_chat_is_not_the_extensions() {
    use crate::assistant::full_mode::TurnOrigin;
    let mut first = message("@@say hello;idle 0.6;end;idle;peer;init;say read it;idle 1.5;end-peer@@", false);
    first["_extension"] = json!("demo.ext");
    first["_notifyOnDone"] = json!(true);
    let mut rig = rig_in("demo", FAKE_CLI, first, |_| {}).await;
    let taken_for = |rig: &Rig| {
        let handle = rig.server.chats.0.lock().unwrap()[&format!("demo/{}", rig.sid)].clone();
        let p = handle.preview.lock().unwrap();
        (p.origin, p.is_extension, p.extension_owner.clone(), p.notify_on_done)
    };
    settle(300).await;
    assert_eq!(taken_for(&rig), (Some(TurnOrigin::Extension), true, Some("demo.ext".into()), true));
    dones(&mut rig, 1).await;
    settle(1000).await;
    assert_eq!(taken_for(&rig), (Some(TurnOrigin::Session), false, None, false));
    assert_eq!(heard(&mut rig).await, ["text:read it", "done:1"]);
    rig.task.abort();
}

/// PPM decided to restart the CLI while the chat sat idle: a turn it opens before it is closed does not run under what it
/// was started with.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_already_decided_comes_before_the_clis_own_turn() {
    for binding in [false, true] {
        let mut rig = assistant("say hello;end;idle 0.5;peer;init;say read it;end-peer").await;
        dones(&mut rig, 1).await;
        settle(150).await;
        if binding {
            let handle = rig.server.chats.0.lock().unwrap()[&format!("__assistant__/{}", rig.sid)].clone();
            handle.preview.lock().unwrap().binding_restart_pending = true;
        } else {
            rig.server.chats.on_assistant_permissions_changed(&rig.server);
        }
        assert_eq!(heard(&mut rig).await, Vec::<String>::new(), "binding: {binding}");
        rig.commands.send(message("go on", true)).await.unwrap();
        assert_eq!(heard(&mut rig).await, ["text:carried on", "done:1"], "binding: {binding}");
        assert_eq!(starts(&rig), 2);
        rig.task.abort();
    }
}

/// The account the CLI is signed in to was removed, switched off or signed out while the chat sat idle: no turn on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cli_on_an_account_that_is_gone_opens_no_turn() {
    for gone in ["DELETE FROM managed_accounts WHERE id='acc'", "UPDATE managed_accounts SET metadata=json_set(metadata,'$.status','disabled')",
        "UPDATE managed_accounts SET metadata=json_set(metadata,'$.reauthRequired',json('true'))"]
    {
        let first = message("@@say hello;end;idle 0.5;peer;init;say read it;end-peer@@", true);
        let mut rig = rig_in("demo", FAKE_CLI, first, |s| crate::accounts::seed_claude_account(s, "acc", "token-old")).await;
        dones(&mut rig, 1).await;
        rig.server._db_anchor.lock().unwrap().execute(gone, []).unwrap();
        assert_eq!(heard(&mut rig).await, Vec::<String>::new(), "{gone}");
        rig.task.abort();
    }
}

/// An account that reached its usage cap: the turn is stopped before it spends, and the chat says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_opened_from_idle_on_an_account_at_its_cap_is_stopped() {
    let first = message("@@say hello;end;idle 0.5;peer;init;say read it;end-peer@@", true);
    let mut rig = rig_in("demo", FAKE_CLI, first, |s| crate::accounts::seed_claude_account(s, "acc", "token-old")).await;
    dones(&mut rig, 1).await;
    rig.server._db_anchor.lock().unwrap().execute("UPDATE managed_accounts SET metadata=json_set(metadata,'$.usageCaps',json('{\"weekly\":50}'))", []).unwrap();
    crate::accounts::seed_claude_usage(&rig.server, "acc", 0.1, 0.9);
    let got = heard(&mut rig).await;
    assert!(got.len() == 2 && got[0].starts_with("error:") && got[1] == "done:null", "{got:?}");
    rig.task.abort();
}

/// The failure before it stays the chat's last while the CLI has only closed an empty delivery, and nothing of a message
/// is left for a tab that reconnects to draw.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delivery_from_idle_that_ran_no_turn_keeps_the_failure_before_it() {
    for (own, kept) in [("end-empty", true), ("say read it;idle 1;end-peer", false)] {
        let mut rig = chat(&format!("billing;end;idle;init;{own}")).await;
        dones(&mut rig, 1).await;
        settle(800).await;
        let handle = rig.server.chats.0.lock().unwrap()[&format!("demo/{}", rig.sid)].clone();
        assert!(handle.cards.lock().unwrap().replay.user_message.is_none(), "{own}");
        heard(&mut rig).await;
        let stop = handle.state.lock().unwrap()["turnStop"].clone();
        let db = crate::storage::open_known(&rig.server.home, Some(rig.server.db_id)).unwrap();
        let stored: i64 = db.query_row("SELECT count(*) FROM chat_turn_stops", [], |r| r.get(0)).unwrap();
        assert_eq!((!stop.is_null(), stored == 1), (kept, kept), "{own}: {stop}");
        rig.task.abort();
    }
}
