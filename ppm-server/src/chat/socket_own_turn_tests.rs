//! ppm/200: what a Claude CLI still owes the chat once its background work ends is never cut short, through the chat
//! actor and a scripted CLI. The CLI closes a background delivery that ran no turn with an empty result of its own
//! (origin `task-notification`, `num_turns` 0) and opens turns by itself for the rest; each case is a sequence seen on
//! the live PPM, where the chat ended with `done` numTurns 0 or nothing at all, and waited for the user to write again.

use super::notify_done_tests::{dones, message, rig_with, sent, settle, Rig};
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
sid, n, owes, ends_on_typing = "", 0, [], None

def say(t):
    global n
    n += 1
    send({"type": "stream_event", "session_id": sid, "parent_tool_use_id": None, "uuid": "d-%d" % n,
          "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": t}}})
    send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "a-%d-%d" % (resumed, n),
          "message": {"role": "assistant", "content": [{"type": "text", "text": t}]}})

def result(turns=1, failed=False):
    ev = {"type": "result", "subtype": "error_during_execution" if failed else "success", "session_id": sid,
          "is_error": failed, "result": "", "num_turns": turns}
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

def own_turns():
    while owes:
        time.sleep(0.05)
        init()
        say(owes.pop(0))
        result()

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
    elif "@@typed-later@@" in text and not resumed:
        if ends_on_typing:
            task("task_notification", ends_on_typing, "completed")
            ends_on_typing = None
        time.sleep(0.6)
        send({"type": "command_lifecycle", "state": "started", "command_uuid": msg.get("uuid", ""), "session_id": sid})
        init()
        say("read what you typed")
        result()
        own_turns()
    elif "@@typed-then-refused@@" in text and not resumed:
        # The CLI answers for the task first, and is refused before it starts on the message.
        open(at("no-orphan"), "w").close()
        init()
        say("the build failed")
        refused()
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
    elif "@@two-end-together@@" in text:
        task("task_started", "bg1")
        task("task_started", "bg2")
        say("waiting for both")
        result()
        time.sleep(0.2)
        task("task_notification", "bg1", "completed")
        task("task_notification", "bg2", "completed")
        init()
        result(0)
        time.sleep(0.05)
        init()
        say("both are in")
        result()
    elif "@@ends-mid-turn@@" in text:
        task("task_started", "bg1")
        say("started the build")
        task("task_notification", "bg1", "completed")
        say("waiting for the build")
        result()
        time.sleep(0.05)
        init()
        say("the build failed")
        result()
    elif "@@two-end-mid-turn" in text:
        # `-typed`: the CLI reads a message typed meanwhile before it answers for either task.
        task("task_started", "bg1")
        task("task_started", "bg2")
        task("task_notification", "bg1", "completed")
        task("task_notification", "bg2", "completed")
        say("waiting for both")
        result()
        owes = ["first is in", "second is in"]
        if "-typed@@" not in text:
            own_turns()
    elif "@@bg-then-typed@@" in text:
        # The turn ends with its task running; the task ends just as a message comes in, which the CLI reads first.
        task("task_started", "bg1")
        say("started the build")
        result()
        owes = ["the build failed"]
        ends_on_typing = "bg1"
    elif "@@slow-own-turn@@" in text:
        task("task_started", "bg1")
        task("task_notification", "bg1", "completed")
        say("waiting for the build")
        result()
        time.sleep(0.05)
        init()
        time.sleep(1.5)
        say("the build failed")
        result()
    elif "@@empty-delivery" in text:
        # One task ends and its delivery runs no turn. `-chatter`: frames that open no turn follow. `-other`: a second
        # task is still running. `-failed`: the delivery ends in an error. `-exits`: the CLI goes right after.
        task("task_started", "bg1")
        if "-other" in text:
            task("task_started", "bg2")
        say("waiting for the build")
        result()
        time.sleep(0.2)
        task("task_notification", "bg1", "completed")
        init()
        result(0, "-failed@@" in text)
        if "-exits@@" in text:
            time.sleep(0.3)
            sys.exit(0)
        if "-chatter@@" in text:
            for _ in range(20):
                time.sleep(0.3)
                task("task_updated", "bg1", "completed")
                send({"type": "system", "subtype": "background_tasks_changed", "tasks": [], "session_id": sid})
                send({"type": "system", "subtype": "status", "status": None, "session_id": sid})
                send({"type": "prompt_suggestion", "suggestion": "run the tests", "session_id": sid})
    elif "@@read-in-the-turn" in text:
        # The turn read its task's end itself: nothing follows. `-exits`: the CLI goes right after.
        open(at("no-orphan"), "w").close()
        task("task_started", "bg1")
        task("task_notification", "bg1", "completed")
        say("the build passed")
        result()
        if "-exits@@" in text:
            time.sleep(0.3)
            sys.exit(0)
"#;

const NUDGE: &str = crate::basic::turns::CONTINUE_NUDGE;

/// Starts a chat whose account's token is replaced while its CLI still runs on the old one (another chat's renewal), so
/// the 401 that follows restarts the CLI on the new one with no request to Anthropic.
async fn refused(token: &str) -> Rig {
    let rig = rig_with(FAKE_CLI, message(token, true), |s| crate::accounts::seed_claude_account(s, "acc", "token-old")).await;
    refuse(&rig).await;
    rig
}

/// Waits until the CLI is about to be refused, replaces the account's token and lets it go on.
async fn refuse(rig: &Rig) {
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

/// f41c2d13 2026-12-15 14:03, f2473b98 2026-12-17 13:13: two tasks ended together, and the first delivery ran no turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_tasks_that_end_together_are_answered_with_no_empty_turn_end() {
    let mut rig = rig_with(FAKE_CLI, message("@@two-end-together@@", true), |_| {}).await;
    assert_eq!(heard(&mut rig, QUIET).await, ["text:waiting for both", "done:1", "text:both are in", "done:1"]);
    rig.task.abort();
}

/// aec418d2 2026-12-14 17:05, fba9964b 2026-12-15 18:34: the task ended during the turn, too late for it to read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_task_that_ends_during_the_turn_is_still_answered_after_it() {
    let mut rig = rig_with(FAKE_CLI, message("@@ends-mid-turn@@", true), |_| {}).await;
    assert_eq!(
        heard(&mut rig, QUIET).await,
        ["text:started the build", "text:waiting for the build", "done:1", "text:the build failed", "done:1"]
    );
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

/// The turn the CLI opened says nothing for longer than the notification's delay: its `init` alone voids the first
/// turn's "Chat completed".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_the_cli_opens_and_is_slow_to_write_in_sends_one_notification_at_its_end() {
    let mut rig = rig_with(FAKE_CLI, message("@@slow-own-turn@@", true), |_| {}).await;
    dones(&mut rig, 1).await;
    settle(1300).await;
    assert_eq!(sent(&rig), 0, "voided: the CLI opened a turn during the delay");
    dones(&mut rig, 1).await;
    settle(2000).await;
    assert_eq!(sent(&rig), 1);
    rig.task.abort();
}

/// A delivery that runs no turn and is followed by none ends the chain: the first turn's end sent nothing (its task was
/// running), so this one's `done` is what tells the user.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_empty_delivery_nothing_follows_still_ends_the_chain_with_one_notification() {
    let mut rig = rig_with(FAKE_CLI, message("@@empty-delivery@@", true), |_| {}).await;
    assert_eq!(heard(&mut rig, QUIET).await, ["text:waiting for the build", "done:1", "done:0"]);
    assert_eq!(sent(&rig), 1);
    rig.task.abort();
}

/// 6 s of frames that open no turn: the wait is counted from the turn's end, not from the last frame.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn frames_that_open_no_turn_do_not_put_the_end_off() {
    let mut rig = rig_with(FAKE_CLI, message("@@empty-delivery-chatter@@", true), |_| {}).await;
    dones(&mut rig, 1).await;
    let since = std::time::Instant::now();
    dones(&mut rig, 1).await;
    assert!(since.elapsed() < std::time::Duration::from_millis(4500), "ended after {:?}", since.elapsed());
    rig.task.abort();
}

/// A second task runs on: the empty delivery still ends, or the chat would read as running for as long as that task does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_empty_delivery_ends_while_another_task_runs_on() {
    let mut rig = rig_with(FAKE_CLI, message("@@empty-delivery-other@@", true), |_| {}).await;
    assert_eq!(heard(&mut rig, QUIET).await, ["text:waiting for the build", "done:1", "done:0"]);
    assert_eq!(sent(&rig), 0, "still working in the background");
    rig.task.abort();
}

/// Typed just before the wait is over and taken by the CLI after it: the CLI is not put away under the message, which is
/// answered once, by the same CLI.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_typed_at_the_end_of_the_wait_is_answered_once() {
    let mut rig = rig_with(FAKE_CLI, message("@@read-in-the-turn@@", true), |_| {}).await;
    dones(&mut rig, 1).await;
    settle(1900).await;
    rig.commands.send(message("@@typed-later@@", true)).await.unwrap();
    assert_eq!(heard(&mut rig, QUIET).await, ["text:read what you typed", "done:1"]);
    assert_eq!((prompted(&rig, "@@typed-later@@"), starts(&rig)), (1, 1));
    rig.task.abort();
}

/// The CLI goes during the wait: the turn had ended, so nothing failed, and the next message starts another CLI.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cli_that_exits_during_the_wait_is_no_error() {
    let mut rig = rig_with(FAKE_CLI, message("@@read-in-the-turn-exits@@", true), |_| {}).await;
    assert_eq!(heard(&mut rig, QUIET).await, ["text:the build passed", "done:1"]);
    assert!(!rig.task.is_finished(), "the turn ended without an error");
    rig.commands.send(message("go on", true)).await.unwrap();
    assert_eq!(heard(&mut rig, QUIET).await, ["text:carried on", "done:1"]);
    assert_eq!(starts(&rig), 2);
    rig.task.abort();
}

/// A changed pick releases the CLI during the wait: it goes at once, with no red line, and the message right after it
/// starts another.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_release_during_the_wait_closes_the_cli_at_once() {
    let mut rig = rig_with(FAKE_CLI, message("@@read-in-the-turn@@", true), |_| {}).await;
    dones(&mut rig, 1).await;
    settle(300).await;
    rig.commands.send(json!({"type":"release_idle","reason":"model_changed"})).await.unwrap();
    rig.commands.send(message("go on", true)).await.unwrap();
    assert_eq!(heard(&mut rig, QUIET).await, ["text:carried on", "done:1"]);
    assert_eq!(starts(&rig), 2);
    rig.task.abort();
}

/// Released while an empty delivery is held back: its `done` is sent before the CLI goes, or the end of the chain would
/// be told to nobody.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_release_during_an_empty_delivery_still_ends_it() {
    let mut rig = rig_with(FAKE_CLI, message("@@empty-delivery@@", true), |_| {}).await;
    dones(&mut rig, 1).await;
    settle(700).await;
    rig.commands.send(json!({"type":"release_idle","reason":"model_changed"})).await.unwrap();
    assert_eq!(heard(&mut rig, QUIET).await, ["done:0"]);
    assert_eq!(sent(&rig), 1);
    rig.task.abort();
}

/// Stopped while an empty delivery is held back: the Stop is the end, with no `done` behind it, and the next message
/// starts another CLI.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_during_an_empty_delivery_is_its_end() {
    let mut rig = rig_with(FAKE_CLI, message("@@empty-delivery@@", true), |_| {}).await;
    dones(&mut rig, 1).await;
    settle(700).await;
    rig.commands.send(json!({"type":"cancel"})).await.unwrap();
    assert_eq!(heard(&mut rig, QUIET).await, Vec::<String>::new());
    assert_eq!(starts(&rig), 1);
    std::fs::write(rig._tmp.path().join("cli/no-orphan"), "").unwrap();
    rig.commands.send(message("go on", true)).await.unwrap();
    assert_eq!(heard(&mut rig, QUIET).await, ["text:carried on", "done:1"]);
    assert_eq!(starts(&rig), 2);
    rig.task.abort();
}

/// The CLI goes while an empty delivery is held back and nothing else runs: that delivery ends as it would have.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cli_that_exits_during_an_empty_delivery_ends_it_once() {
    let mut rig = rig_with(FAKE_CLI, message("@@empty-delivery-exits@@", true), |_| {}).await;
    assert_eq!(heard(&mut rig, QUIET).await, ["text:waiting for the build", "done:1", "done:0"]);
    assert!(!rig.task.is_finished(), "the turn ended without an error");
    rig.task.abort();
}

/// The CLI goes with a task still running: that is a failure, as it always was, and the failure's own `done` is the only
/// one (`execute` writes it; here the turn's error ends the rig's task).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cli_that_exits_with_a_task_still_running_is_an_error() {
    let mut rig = rig_with(FAKE_CLI, message("@@empty-delivery-other-exits@@", true), |_| {}).await;
    assert_eq!(heard(&mut rig, QUIET).await, ["text:waiting for the build", "done:1"]);
    assert!(rig.task.is_finished(), "the exit is reported");
}

/// Only a delivery that succeeded is held back: one that failed says so at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_empty_delivery_that_failed_is_told_at_once() {
    let mut rig = rig_with(FAKE_CLI, message("@@empty-delivery-failed@@", true), |_| {}).await;
    dones(&mut rig, 1).await;
    let since = std::time::Instant::now();
    dones(&mut rig, 1).await;
    assert!(since.elapsed() < std::time::Duration::from_millis(1500), "ended after {:?}", since.elapsed());
    rig.task.abort();
}

/// Two tasks ended during the turn and the CLI answers for each in a turn of its own: the first answer does not settle
/// what it owes for the second.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_tasks_that_end_during_the_turn_are_both_answered_after_it() {
    let mut rig = rig_with(FAKE_CLI, message("@@two-end-mid-turn@@", true), |_| {}).await;
    assert_eq!(
        heard(&mut rig, QUIET).await,
        ["text:waiting for both", "done:1", "text:first is in", "done:1", "text:second is in", "done:1"]
    );
    assert_eq!(starts(&rig), 1);
    rig.task.abort();
}

/// The same with a message typed before either answer: the turn it opens does not settle them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_typed_before_the_answers_leaves_them_owed() {
    let mut rig = rig_with(FAKE_CLI, message("@@two-end-mid-turn-typed@@", true), |_| {}).await;
    dones(&mut rig, 1).await;
    settle(200).await;
    rig.commands.send(message("@@typed-later@@", true)).await.unwrap();
    assert_eq!(
        heard(&mut rig, QUIET).await,
        ["text:read what you typed", "done:1", "text:first is in", "done:1", "text:second is in", "done:1"]
    );
    assert_eq!((prompted(&rig, "@@typed-later@@"), starts(&rig)), (1, 1));
    rig.task.abort();
}

/// A message typed while an empty delivery is held back, then a 401 in the turn the CLI answers with: the restarted CLI
/// carries on, and the delivery of the old one neither ends nor puts it away. (What becomes of the typed message is not
/// this test's.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cli_restarted_with_a_message_on_its_way_owes_no_empty_delivery() {
    let mut rig = rig_with(FAKE_CLI, message("@@empty-delivery@@", true), |s| {
        crate::accounts::seed_claude_account(s, "acc", "token-old")
    })
    .await;
    dones(&mut rig, 1).await;
    settle(700).await;
    rig.commands.send(message("@@typed-then-refused@@", true)).await.unwrap();
    // Past the wait: only the message on its way keeps the delivery back.
    settle(2500).await;
    refuse(&rig).await;
    assert_eq!(heard(&mut rig, QUIET).await, ["text:the build failed", "retry", "text:carried on", "done:1"]);
    assert_eq!(starts(&rig), 2);
    rig.task.abort();
}

/// PPM ends the SDK host itself while an empty delivery is held back and another task runs: no error, and the delivery
/// still ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_ppm_ends_during_an_empty_delivery_ends_it_without_an_error() {
    let mut rig = rig_with(FAKE_CLI, message("@@empty-delivery-other-exits@@", true), |_| {}).await;
    set_test_host_ends(&rig._tmp.path().join("demo"));
    assert_eq!(heard(&mut rig, QUIET).await, ["text:waiting for the build", "done:1", "done:0"]);
    assert!(!rig.task.is_finished(), "the turn ended without an error");
    rig.task.abort();
}

/// The task ends after the turn, as a message comes in that the CLI takes first: the message's turn does not settle the
/// answer the CLI still owes for the task.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_task_that_ends_as_a_message_comes_in_is_still_answered() {
    let mut rig = rig_with(FAKE_CLI, message("@@bg-then-typed@@", true), |_| {}).await;
    dones(&mut rig, 1).await;
    rig.commands.send(message("@@typed-later@@", true)).await.unwrap();
    assert_eq!(heard(&mut rig, QUIET).await, ["text:read what you typed", "done:1", "text:the build failed", "done:1"]);
    assert_eq!((prompted(&rig, "@@typed-later@@"), starts(&rig)), (1, 1));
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
