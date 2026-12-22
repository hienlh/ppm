//! ppm/200: what a Claude CLI still owes the chat once its background work ends is never cut short, through the chat
//! actor and a scripted CLI. The CLI closes a background delivery that ran no turn with an empty result of its own
//! (origin `task-notification`, `num_turns` 0) and opens turns by itself for the rest; each case is a sequence seen on
//! the live PPM, where the chat ended with `done` numTurns 0 or nothing at all, and waited for the user to write again.

use super::notify_done_tests::{dones, message, rig_with, settle, Rig};
use super::*;

/// Plays the script its first prompt names. A second start is the CLI resumed after the 401: it reports the tasks the
/// first one orphaned before it reads its input, as CLI 2.1.332 does, then answers whatever it is sent. Every prompt is
/// kept in `prompts` beside the script and every start adds a byte to `started`; `ready` says the first CLI is about to
/// be refused and `go` lets it.
const FAKE_CLI: &str = r#"#!/usr/bin/env python3
import json, os, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
def at(name):
    return os.path.join(HERE, name)

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

resumed = os.path.exists(at("started"))
with open(at("started"), "a") as f:
    f.write("x")
sid, n = "", 0

def say(t):
    global n
    n += 1
    send({"type": "stream_event", "session_id": sid, "parent_tool_use_id": None, "uuid": "d-%d" % n,
          "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": t}}})
    send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "a-%d-%d" % (resumed, n),
          "message": {"role": "assistant", "content": [{"type": "text", "text": t}]}})

def result(turns=1):
    ev = {"type": "result", "subtype": "success", "session_id": sid, "is_error": False, "result": "", "num_turns": turns}
    if turns == 0:
        ev["origin"] = {"kind": "task-notification"}
    send(ev)

def init():
    send({"type": "system", "subtype": "init", "session_id": sid, "mcp_servers": []})

def task(subtype, tid, status=None):
    ev = {"type": "system", "subtype": subtype, "task_id": tid, "tool_use_id": "toolu_" + tid, "session_id": sid}
    if status:
        ev.update({"status": status, "output_file": "", "summary": status})
    send(ev)

def refused():
    open(at("ready"), "w").close()
    while not os.path.exists(at("go")):
        time.sleep(0.01)
    send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "refused", "error": "authentication_failed",
          "message": {"role": "assistant", "content": [{"type": "text", "text": "Failed to authenticate: OAuth token revoked."}]}})

for line in sys.stdin:
    msg = json.loads(line)
    if msg.get("type") == "control_request":
        send({"type": "control_response", "response": {"subtype": "success", "request_id": msg["request_id"], "response": {}}})
        if resumed and msg["request"].get("subtype") == "initialize" and not os.path.exists(at("no-orphan")):
            task("task_notification", "bg1", "stopped")
            init()
            result(0)
        continue
    if msg.get("type") != "user":
        continue
    sid, text = msg["session_id"], json.dumps(msg["message"]["content"])
    with open(at("prompts"), "a") as f:
        f.write(json.dumps(text) + "\n")
    if "@@failed-then" in text:
        # The turn fails while its task runs, then the CLI opens a turn by itself that succeeds: with its
        # `task_notification` first, or (`-init`, a Monitor's event) with `init` alone.
        task("task_started", "bg1")
        say("started the build")
        send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "refused", "error": "billing_error",
              "message": {"role": "assistant", "content": [{"type": "text", "text": "Your workspace is out of credits."}]}})
        result()
        time.sleep(0.2)
        if "-init@@" not in text:
            task("task_notification", "bg1", "completed")
        init()
        if "-empty@@" in text:
            # The delivery runs no turn: the failed one is still the chat's last.
            result(0)
        else:
            say("the build passed")
            result()
    elif resumed:
        time.sleep(0.2)
        init()
        say("carried on")
        result()
    elif "@@refused-mid-turn@@" in text:
        task("task_started", "bg1")
        say("waiting for the build")
        refused()
    elif "@@refused-own-turn@@" in text:
        task("task_started", "bg1")
        say("waiting for the monitor")
        result()
        init()
        refused()
    elif "@@refused-no-turn@@" in text:
        open(at("no-orphan"), "w").close()
        task("task_started", "bg1")
        say("waiting for the agent")
        result()
        refused()
    elif "@@refused-no-turn-orphan@@" in text:
        task("task_started", "bg1")
        say("waiting for the agent")
        result()
        refused()
"#;

const NUDGE: &str = crate::basic::turns::CONTINUE_NUDGE;

/// Starts a chat whose account's token is replaced while its CLI still runs on the old one (another chat's renewal), so
/// the 401 that follows restarts the CLI on the new one with no request to Anthropic.
async fn refused(token: &str) -> Rig {
    let rig = rig_with(FAKE_CLI, message(token, true), |s| crate::accounts::seed_claude_account(s, "acc", "token-old")).await;
    let cli = rig._tmp.path().join("cli");
    for _ in 0..1000 {
        if cli.join("ready").exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(cli.join("ready").exists(), "the CLI got to its refused request");
    crate::accounts::seed_claude_account(&rig.server, "acc", "token-new");
    std::fs::write(cli.join("go"), "").unwrap();
    rig
}

/// The chat's text and turn ends, in order, until nothing came for `quiet`: `text:…`, `done:<numTurns>`, `retry`,
/// `error`.
async fn heard(rig: &mut Rig, quiet: std::time::Duration) -> Vec<String> {
    let mut out = Vec::new();
    while let Ok(Ok(ev)) = tokio::time::timeout(quiet, rig.events.recv()).await {
        match ev["type"].as_str() {
            Some("text") => out.push(format!("text:{}", ev["content"].as_str().unwrap_or(""))),
            Some("done") => out.push(format!("done:{}", ev["numTurns"])),
            Some("account_retry") => out.push("retry".into()),
            Some("error") => out.push("error".into()),
            _ => {}
        }
    }
    out
}

/// How often the CLIs of this chat were told to carry on.
fn nudges(rig: &Rig) -> usize {
    prompted(rig, NUDGE)
}

/// How many CLIs the chat started.
fn starts(rig: &Rig) -> usize {
    std::fs::read(rig._tmp.path().join("cli/started")).unwrap().len()
}

/// How often the CLIs were sent a prompt with `token` in it.
fn prompted(rig: &Rig, token: &str) -> usize {
    let prompts = std::fs::read_to_string(rig._tmp.path().join("cli/prompts")).unwrap();
    prompts.lines().filter(|l| l.contains(token)).count()
}

const QUIET: std::time::Duration = std::time::Duration::from_secs(4);

/// a4c769af 2026-12-14 17:18, cef0075d and c653b362 2026-12-16 16:02, 16:06: the turn had written text before the 401.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_refused_after_it_wrote_text_goes_on_past_the_orphans_empty_result() {
    let mut rig = refused("@@refused-mid-turn@@").await;
    assert_eq!(heard(&mut rig, QUIET).await, ["text:waiting for the build", "retry", "text:carried on", "done:1"]);
    assert_eq!(nudges(&rig), 1);
    rig.task.abort();
}

/// eef63056 2026-12-14 17:26: a Monitor event had the CLI open a turn by itself, which PPM took for no turn at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_the_cli_opened_for_a_running_monitor_goes_on_after_a_401() {
    let mut rig = refused("@@refused-own-turn@@").await;
    assert_eq!(heard(&mut rig, QUIET).await, ["text:waiting for the monitor", "done:1", "retry", "text:carried on", "done:1"]);
    assert_eq!(nudges(&rig), 1);
    rig.task.abort();
}

/// TS 1f1b0d8a2: a background agent's request refused with no turn running opens none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_401_with_no_turn_running_opens_none() {
    let mut rig = refused("@@refused-no-turn@@").await;
    assert_eq!(heard(&mut rig, QUIET).await, ["text:waiting for the agent", "done:1", "retry"]);
    assert_eq!(nudges(&rig), 0);
    rig.task.abort();
}

/// The same with the orphan the resumed CLI reports: its empty delivery ends as it always did, nothing is asked of the
/// CLI, and the chat takes the next message.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_401_with_no_turn_running_and_an_orphan_opens_none_either() {
    let mut rig = refused("@@refused-no-turn-orphan@@").await;
    assert_eq!(heard(&mut rig, QUIET).await, ["text:waiting for the agent", "done:1", "retry", "done:0"]);
    assert_eq!(nudges(&rig), 0);
    rig.commands.send(message("go on", true)).await.unwrap();
    assert_eq!(heard(&mut rig, QUIET).await, ["text:carried on", "done:1"]);
    assert_eq!(starts(&rig), 2, "the resumed CLI was kept");
    rig.task.abort();
}

/// How this chat's turns were told (to the Assistant and Telegram) to have ended, in order: the outcome and the error.
/// The caller holds `PORTS_LOCK` and subscribed before the turns ran.
pub(super) fn turn_ends(
    rx: &mut broadcast::Receiver<crate::assistant::telegram::ports::Lifecycle>,
    sid: &str,
) -> Vec<(crate::assistant::telegram::ports::Outcome, Option<String>)> {
    use crate::assistant::telegram::ports::Lifecycle;
    let mut out = Vec::new();
    loop {
        match rx.try_recv() {
            Ok(Lifecycle::TurnEnded { session_id, outcome, error, .. }) if session_id == sid => out.push((outcome, error)),
            Ok(_) | Err(broadcast::error::TryRecvError::Lagged(_)) => {}
            Err(_) => return out,
        }
    }
}

/// ppm/247: the turn the CLI opens by itself after a failed one takes neither its stop nor its error.
async fn the_clis_own_turn_after_a_failed_one_ends_clean(token: &str) {
    use crate::assistant::telegram::ports::Outcome;
    let _ports = crate::assistant::telegram::inbound::tests::PORTS_LOCK.lock().await;
    let mut lifecycle = None;
    let mut rig = rig_with(FAKE_CLI, message(token, true), |s| {
        crate::assistant::chat_control::install(s.clone());
        lifecycle = Some(crate::assistant::telegram::ports::get().unwrap().lifecycle.subscribe());
    })
    .await;
    dones(&mut rig, 2).await;
    let db = crate::storage::open_known(&rig.server.home, Some(rig.server.db_id)).unwrap();
    let stored = || -> i64 { db.query_row("SELECT count(*) FROM chat_turn_stops WHERE id=?", [&rig.sid], |r| r.get(0)).unwrap() };
    let titles = || -> Vec<String> {
        let feed = crate::notifications::feed::list(&db, Some(50.0), None).unwrap();
        feed["rows"].as_array().unwrap().iter().map(|r| r["title"].as_str().unwrap_or("").to_owned()).collect()
    };
    // Past the notification delay.
    for _ in 0..100 {
        if !titles().is_empty() && stored() == 0 {
            break;
        }
        settle(50).await;
    }
    settle(1500).await;
    let titles = titles();
    // With `init` alone the task still runs, so the chat is not done and says nothing yet.
    assert_eq!(titles.iter().any(|t| t.starts_with("Chat completed")), !token.contains("-init@@"), "{titles:?}");
    assert!(!titles.iter().any(|t| t.starts_with("Chat stopped")), "{titles:?}");
    let state = rig.server.chats.0.lock().unwrap()[&format!("demo/{}", rig.sid)].state.lock().unwrap().clone();
    assert!(state["turnStop"].is_null(), "{state}");
    assert_eq!(stored(), 0);
    let ends = turn_ends(lifecycle.as_mut().unwrap(), &rig.sid);
    assert_eq!(ends.len(), 2, "{ends:?}");
    assert_eq!(ends[0].0, Outcome::Failed, "{ends:?}");
    assert_eq!(ends[1], (Outcome::Done, None), "{ends:?}");
    rig.task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_opened_for_a_task_after_a_failed_one_takes_no_stop_from_it() {
    the_clis_own_turn_after_a_failed_one_ends_clean("@@failed-then-notified@@").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_opened_by_init_alone_after_a_failed_one_takes_no_stop_from_it() {
    the_clis_own_turn_after_a_failed_one_ends_clean("@@failed-then-init@@").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delivery_that_ran_no_turn_after_a_failed_one_keeps_its_stop() {
    use crate::assistant::telegram::ports::Outcome;
    let _ports = crate::assistant::telegram::inbound::tests::PORTS_LOCK.lock().await;
    let mut lifecycle = None;
    let mut rig = rig_with(FAKE_CLI, message("@@failed-then-empty@@", true), |s| {
        crate::assistant::chat_control::install(s.clone());
        lifecycle = Some(crate::assistant::telegram::ports::get().unwrap().lifecycle.subscribe());
    })
    .await;
    dones(&mut rig, 2).await;
    settle(500).await;
    let state = rig.server.chats.0.lock().unwrap()[&format!("demo/{}", rig.sid)].state.lock().unwrap().clone();
    assert!(!state["turnStop"].is_null(), "{state}");
    let ends = turn_ends(lifecycle.as_mut().unwrap(), &rig.sid);
    assert_eq!(ends.iter().map(|e| e.0.clone()).collect::<Vec<_>>(), [Outcome::Failed, Outcome::Failed], "{ends:?}");
    rig.task.abort();
}
