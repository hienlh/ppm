//! Step 4 (docs/design/sdk-host.md §2 "Ops"): `query.open/send/endInput/interrupt/close/control` through the real
//! host and the pinned SDK, against a fake CLI (`fake-claude-cli.ts`) that speaks the CLI's control protocol.
#![cfg(unix)]

mod common;

use common::{alive, config, gone_within, ready};
use ppm_sdk_host::{QueryEvent, SdkHost};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;

/// A launcher for the fake CLI in `dir`: the SDK spawns it as it would a native `claude`.
fn fake_cli(dir: &Path) -> PathBuf {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fake-claude-cli.ts");
    let bun = which_bun();
    let launcher = dir.join("claude");
    std::fs::write(&launcher, format!("#!/bin/sh\nexec '{}' '{}' \"$@\"\n", bun.display(), script.display())).unwrap();
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
    launcher
}

fn which_bun() -> PathBuf {
    for dir in std::env::var("PATH").unwrap_or_default().split(':') {
        let candidate = Path::new(dir).join("bun");
        if candidate.is_file() {
            return candidate;
        }
    }
    panic!("bun is not on PATH");
}

struct Fixture {
    _dir: tempfile::TempDir,
    home: PathBuf,
    project: PathBuf,
    cli: PathBuf,
    log: PathBuf,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("ppm");
    let project = dir.path().join("project");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    let cli = fake_cli(dir.path());
    let log = dir.path().join("cli.log");
    Fixture { home, project, cli, log, _dir: dir }
}

impl Fixture {
    /// The options a chat sends (TS `buildQueryOptions`, trimmed to what the fake reads), with the env complete.
    fn options(&self, session: &str, extra_env: &[(&str, &str)]) -> Value {
        let mut env = json!({"PATH": std::env::var("PATH").unwrap(), "HOME": self.home, "FAKE_CLI_LOG": self.log,
            "ANTHROPIC_API_KEY": "", "CLAUDE_CODE_OAUTH_TOKEN": "", "ANTHROPIC_BASE_URL": "", "ANTHROPIC_AUTH_TOKEN": ""});
        for (k, v) in extra_env {
            env[*k] = json!(v);
        }
        json!({"pathToClaudeCodeExecutable": self.cli, "sessionId": session, "cwd": self.project, "env": env,
            "settingSources": ["user", "project"], "settings": {"permissions": {"allow": [], "deny": []}},
            "allowedTools": [], "permissionMode": "default", "allowDangerouslySkipPermissions": false,
            "includePartialMessages": true, "promptSuggestions": true,
            "mcpServers": {"ppm-tabs": {"type": "http", "url": "http://127.0.0.1:9/mcp", "headers": {"Authorization": "Bearer SECRET-TOKEN"}}}})
    }

    fn records(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
}

async fn next(rx: &mut UnboundedReceiver<QueryEvent>, what: &str) -> QueryEvent {
    tokio::time::timeout(Duration::from_secs(30), rx.recv())
        .await
        .unwrap_or_else(|_| panic!("no event while waiting for {what}"))
        .unwrap_or_else(|| panic!("watcher closed while waiting for {what}"))
}

/// The next event that is not a message, stderr or spawn.
async fn next_message(rx: &mut UnboundedReceiver<QueryEvent>, what: &str) -> Value {
    loop {
        match next(rx, what).await {
            QueryEvent::Message(m) => return m,
            QueryEvent::Stderr(_) | QueryEvent::Spawned { .. } => continue,
            other => panic!("{what}: unexpected {other:?}"),
        }
    }
}

async fn next_call(rx: &mut UnboundedReceiver<QueryEvent>, what: &str) -> (u64, String, Value) {
    loop {
        match next(rx, what).await {
            QueryEvent::Call { gen, id, call } => return (gen, id, call),
            QueryEvent::Stderr(_) | QueryEvent::Spawned { .. } | QueryEvent::Message(_) => continue,
            other => panic!("{what}: unexpected {other:?}"),
        }
    }
}

fn hooks() -> Value {
    json!({"PreToolUse": [{"callbacks": ["approve-write"]}]})
}

#[tokio::test]
async fn a_turn_asks_can_use_tool_and_the_hook_through_calls_and_ends_when_closed() {
    let f = fixture();
    let (config, _logs) = config(&f.home);
    let host = SdkHost::start(config);
    ready(&host, 1).await;
    let session = "11111111-1111-4111-8111-111111111111";
    let mut rx = host.watch_query("q1", Some(session));
    let opened = host
        .request("query.open", json!({"q": "q1", "options": f.options(session, &[]), "hooks": hooks(), "canUseTool": true, "stderr": true}))
        .await
        .unwrap();
    let pid = opened["pid"].as_u64().expect("query.open answers the CLI's pid") as u32;
    assert!(alive(pid));
    assert_eq!(host.clis().session(session).map(|r| r.pid), Some(pid), "the spawn is recorded under its session");

    let init = host.request("query.control", json!({"q": "q1", "method": "initializationResult"})).await.unwrap();
    assert_eq!(init["value"]["fake"], true, "the CLI's initialize answer: {init}");
    // The MCP servers went through a 0600 file named on argv and deleted once the CLI answered.
    let started = f.records().into_iter().find(|r| r.get("argv").is_some()).unwrap();
    let argv: Vec<String> = serde_json::from_value(started["argv"].clone()).unwrap();
    assert!(!argv.iter().any(|a| a.contains("SECRET-TOKEN")), "no token on argv: {argv:?}");
    let at = argv.iter().position(|a| a == "--mcp-config").expect("--mcp-config");
    assert!(argv[at + 1].starts_with(f.home.join("claude-mcp-config").to_str().unwrap()), "{argv:?}");
    assert_eq!(started["mcpConfig"]["mcpServers"]["ppm-tabs"]["headers"]["Authorization"], "Bearer SECRET-TOKEN");
    for _ in 0..50 {
        if !Path::new(&argv[at + 1]).exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!Path::new(&argv[at + 1]).exists(), "the MCP config file is deleted after initialize");
    // The CLI's env is the options' env, nothing of the host's own.
    let env = started["env"].as_object().unwrap();
    assert_eq!(env.get("ANTHROPIC_API_KEY"), Some(&json!("")));
    assert!(env.get("PPM_SDK_HOST_GEN").is_none(), "the host's own env never reaches the CLI");

    host.request("query.send", json!({"q": "q1", "message": {"type": "user", "session_id": session, "parent_tool_use_id": null,
        "message": {"role": "user", "content": "tool"}}}))
        .await
        .unwrap();
    let (gen, id, call) = next_call(&mut rx, "canUseTool").await;
    assert_eq!(call["kind"], "canUseTool");
    assert_eq!(call["tool"], "Bash");
    assert_eq!(call["input"], json!({"command": "ls"}));
    assert_eq!(call["ctx"]["toolUseID"], "tu1");
    host.reply(gen, "q1", &id, Ok(json!({"behavior": "allow", "updatedInput": {"command": "ls -la"}}))).unwrap();
    let (gen, id, call) = next_call(&mut rx, "hook").await;
    assert_eq!((call["kind"].as_str(), call["event"].as_str(), call["name"].as_str()), (Some("hook"), Some("PreToolUse"), Some("approve-write")));
    assert_eq!(call["input"]["tool_name"], "Bash");
    assert_eq!(call["toolUseID"], "tu1");
    host.reply(gen, "q1", &id, Ok(json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "allow"}}))).unwrap();
    let answer = loop {
        let m = next_message(&mut rx, "assistant").await;
        if m["type"] == "assistant" {
            break m;
        }
    };
    let said: Value = serde_json::from_str(answer["message"]["content"][0]["text"].as_str().unwrap()).unwrap();
    // The CLI got Rust's replies, as the SDK hands a callback's result back (canUseTool with its toolUseID).
    assert_eq!(said["replies"][0]["response"]["behavior"], "allow");
    assert_eq!(said["replies"][0]["response"]["updatedInput"], json!({"command": "ls -la"}));
    assert_eq!(said["replies"][0]["response"]["toolUseID"], "tu1");
    assert_eq!(said["replies"][1]["response"]["hookSpecificOutput"]["permissionDecision"], "allow");
    loop {
        let m = next_message(&mut rx, "result").await;
        if m["type"] == "result" {
            break;
        }
    }

    let usage = host.request("query.control", json!({"q": "q1", "method": "getContextUsage", "args": [{"detail": "full"}]})).await.unwrap();
    assert_eq!(usage["value"]["fake"], true);
    let refused = host.request("query.control", json!({"q": "q1", "method": "close"})).await.unwrap_err();
    assert!(refused.to_string().contains("not_allowed"), "{refused}");

    let closed = host.request("query.close", json!({"q": "q1"})).await.unwrap();
    assert_eq!(closed["exited"], true, "{closed}");
    assert!(!alive(pid));
    assert!(host.clis().session(session).is_none(), "the exit clears the record");
    host.shutdown().await;
}

#[tokio::test]
async fn close_waits_for_a_cli_that_ignores_sigterm_and_kills_its_group() {
    let f = fixture();
    let (config, _logs) = config(&f.home);
    let host = SdkHost::start(config);
    ready(&host, 1).await;
    let session = "22222222-2222-4222-8222-222222222222";
    let _rx = host.watch_query("q2", Some(session));
    let opened = host
        .request("query.open", json!({"q": "q2", "options": f.options(session, &[("FAKE_CLI_IGNORE_TERM", "1")]), "canUseTool": true}))
        .await
        .unwrap();
    let pid = opened["pid"].as_u64().unwrap() as u32;
    host.request("query.control", json!({"q": "q2", "method": "initializationResult"})).await.unwrap();
    let started = std::time::Instant::now();
    let closed = host.request("query.close", json!({"q": "q2", "groupGraceMs": 500})).await.unwrap();
    assert_eq!(closed["exited"], true, "{closed}");
    assert!(!alive(pid));
    assert!(started.elapsed() >= Duration::from_millis(400), "answered only after the grace and the kill");
    host.shutdown().await;
}

/// A close already waiting out a long grace (a dropped link's) is brought forward by a later, shorter one (a Stop):
/// the group is killed at the shorter grace, and both closes answer then.
#[tokio::test]
async fn a_later_close_brings_the_group_kill_forward() {
    let f = fixture();
    let (config, _logs) = config(&f.home);
    let host = SdkHost::start(config);
    ready(&host, 1).await;
    let session = "44444444-4444-4444-8444-444444444444";
    let _rx = host.watch_query("q4", Some(session));
    let opened = host
        .request("query.open", json!({"q": "q4", "options": f.options(session, &[("FAKE_CLI_IGNORE_TERM", "1")]), "canUseTool": true}))
        .await
        .unwrap();
    let pid = opened["pid"].as_u64().unwrap() as u32;
    host.request("query.control", json!({"q": "q4", "method": "initializationResult"})).await.unwrap();
    let started = std::time::Instant::now();
    let first = {
        let host = host.clone();
        tokio::spawn(async move { host.request("query.close", json!({"q": "q4", "groupGraceMs": 20000})).await })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    let second = host.request("query.close", json!({"q": "q4", "groupGraceMs": 500})).await.unwrap();
    assert_eq!(second["exited"], true, "{second}");
    assert!(!alive(pid));
    let first = first.await.unwrap().unwrap();
    assert_eq!(first["exited"], true, "{first}");
    assert!(started.elapsed() < Duration::from_secs(5), "killed at the shorter grace: {:?}", started.elapsed());
    host.shutdown().await;
}

#[tokio::test]
async fn a_resume_kills_the_session_s_previous_cli_first() {
    let f = fixture();
    let (config, _logs) = config(&f.home);
    let host = SdkHost::start(config);
    ready(&host, 1).await;
    let session = "33333333-3333-4333-8333-333333333333";
    let _rx = host.watch_query("q3", Some(session));
    let opened = host
        .request("query.open", json!({"q": "q3", "options": f.options(session, &[("FAKE_CLI_IGNORE_TERM", "1")]), "canUseTool": true}))
        .await
        .unwrap();
    let pid = opened["pid"].as_u64().unwrap() as u32;
    host.request("query.control", json!({"q": "q3", "method": "initializationResult"})).await.unwrap();
    // The old CLI is still alive (it ignores SIGTERM and its query was never closed) when a turn resumes the
    // session: Rust (`claude_host::open`) frees the session first, then opens the resume.
    host.forget_query("q3");
    host.ensure_session_free(session).await.unwrap();
    assert!(gone_within(pid, 100).await, "SIGKILLed and waited for");
    assert!(host.clis().session(session).is_none(), "the old CLI's record is gone before the resume");
    let mut options = f.options(session, &[]);
    options.as_object_mut().unwrap().remove("sessionId");
    options["resume"] = json!(session);
    let _rx = host.watch_query("q3b", Some(session));
    let resumed = host.request("query.open", json!({"q": "q3b", "options": options, "canUseTool": true})).await.unwrap();
    let new_pid = resumed["pid"].as_u64().unwrap() as u32;
    assert_ne!(new_pid, pid);
    assert_eq!(host.clis().session(session).map(|r| r.pid), Some(new_pid), "only the new CLI runs the session");
    host.request("query.control", json!({"q": "q3b", "method": "initializationResult"})).await.unwrap();
    let argv: Vec<Vec<String>> = f
        .records()
        .into_iter()
        .filter_map(|r| r.get("argv").map(|a| serde_json::from_value(a.clone()).unwrap()))
        .collect();
    assert_eq!(argv.len(), 2, "{argv:?}");
    // The SDK passes it as `--resume <id>` or `--resume=<id>`.
    let resumed_id = argv[1]
        .iter()
        .enumerate()
        .find_map(|(i, a)| a.strip_prefix("--resume=").map(str::to_owned).or_else(|| (a == "--resume").then(|| argv[1][i + 1].clone())))
        .unwrap_or_else(|| panic!("the second CLI resumes: {:?}", argv[1]));
    assert_eq!(resumed_id, session);
    host.request("query.close", json!({"q": "q3b"})).await.unwrap();
    host.shutdown().await;
}

/// TS aborts `askSideQuestion` when its caller gives up; `query.abortControl` does that for Rust, and the SDK then
/// tells the CLI to cancel the question.
#[tokio::test]
async fn an_aborted_side_question_is_cancelled_at_the_cli() {
    let f = fixture();
    let (config, _logs) = config(&f.home);
    let host = SdkHost::start(config);
    ready(&host, 1).await;
    let session = "66666666-6666-4666-8666-666666666666";
    let _rx = host.watch_query("q6", Some(session));
    host.request("query.open", json!({"q": "q6", "options": f.options(session, &[]), "canUseTool": true})).await.unwrap();
    host.request("query.control", json!({"q": "q6", "method": "initializationResult"})).await.unwrap();
    let asking = {
        let host = host.clone();
        tokio::spawn(async move {
            host.request("query.control", json!({"q": "q6", "method": "askSideQuestion", "args": ["why", {}], "abortId": "r1"})).await
        })
    };
    let asked = |f: &Fixture| f.records().iter().find_map(|r| r.get("sideQuestion").cloned());
    for _ in 0..250 {
        if asked(&f).is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(asked(&f), Some(json!("why")));
    let wrong = host.request("query.abortControl", json!({"q": "q6", "abortId": "other"})).await.unwrap();
    assert_eq!(wrong["aborted"], false);
    let aborted = host.request("query.abortControl", json!({"q": "q6", "abortId": "r1"})).await.unwrap();
    assert_eq!(aborted["aborted"], true);
    let answer = tokio::time::timeout(Duration::from_secs(10), asking).await.expect("the call ends once aborted").unwrap();
    assert!(answer.is_err(), "an aborted question is an error: {answer:?}");
    let cancelled = |f: &Fixture| f.records().iter().any(|r| r.get("cancel").is_some());
    for _ in 0..250 {
        if cancelled(&f) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(cancelled(&f), "the CLI got control_cancel_request: {:?}", f.records());
    host.request("query.close", json!({"q": "q6"})).await.unwrap();
    host.shutdown().await;
}

/// §5 env: the CLI runs with the options' `env`, and the empty auth keys Rust's `buildQueryEnv` port sets keep a
/// project's `.env` out. The fake CLI is a Bun script started in the project, so it loads that `.env` the way the
/// real (Bun-built) CLI does; Bun never overrides a variable that is set, even to "".
#[tokio::test]
async fn the_cli_keeps_the_empty_auth_keys_over_the_project_s_dotenv() {
    let f = fixture();
    std::fs::write(
        f.project.join(".env"),
        "ANTHROPIC_API_KEY=POISON_PROJECT\nCLAUDE_CODE_OAUTH_TOKEN=POISON_PROJECT\nANTHROPIC_BASE_URL=POISON_PROJECT\nANTHROPIC_AUTH_TOKEN=POISON_PROJECT\nPOISON_ONLY_IN_DOTENV=POISON_PROJECT\n",
    )
    .unwrap();
    let (config, _logs) = config(&f.home);
    let host = SdkHost::start(config);
    ready(&host, 1).await;
    let session = "55555555-5555-4555-8555-555555555555";
    let _rx = host.watch_query("q5", Some(session));
    host.request("query.open", json!({"q": "q5", "options": f.options(session, &[]), "canUseTool": true})).await.unwrap();
    host.request("query.control", json!({"q": "q5", "method": "initializationResult"})).await.unwrap();
    let started = f.records().into_iter().find(|r| r.get("argv").is_some()).unwrap();
    let env = started["env"].as_object().unwrap();
    // The trap is live in this CLI: a key the options leave out is filled from the project's .env.
    assert_eq!(env.get("POISON_ONLY_IN_DOTENV"), Some(&json!("POISON_PROJECT")), "{env:?}");
    for key in ["ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN"] {
        assert_eq!(env.get(key), Some(&json!("")), "{key}: {env:?}");
    }
    host.request("query.close", json!({"q": "q5"})).await.unwrap();
    host.shutdown().await;
}

#[tokio::test]
async fn interrupt_end_input_and_unknown_queries() {
    let f = fixture();
    let (config, _logs) = config(&f.home);
    let host = SdkHost::start(config);
    ready(&host, 1).await;
    let session = "44444444-4444-4444-8444-444444444444";
    let mut rx = host.watch_query("q4", Some(session));
    let opened = host.request("query.open", json!({"q": "q4", "options": f.options(session, &[])})).await.unwrap();
    let pid = opened["pid"].as_u64().unwrap() as u32;
    host.request("query.interrupt", json!({"q": "q4"})).await.unwrap();
    let missing = host.request("query.send", json!({"q": "nope", "message": {"type": "user"}})).await.unwrap_err();
    assert!(missing.to_string().contains("no_query"), "{missing}");
    let twice = host.request("query.open", json!({"q": "q4", "options": f.options(session, &[])})).await.unwrap_err();
    assert!(twice.to_string().contains("exists"), "{twice}");
    // Closing the input ends the CLI (it exits on stdin EOF), which ends the stream.
    host.request("query.endInput", json!({"q": "q4"})).await.unwrap();
    let mut saw_exit = false;
    while let Ok(Some(event)) = tokio::time::timeout(Duration::from_secs(20), rx.recv()).await {
        if let QueryEvent::Exit { .. } = event {
            saw_exit = true;
            break;
        }
    }
    assert!(saw_exit);
    assert!(gone_within(pid, 2000).await);
    host.shutdown().await;
}

/// A turn's start through the host, timed (docs/design/sdk-host-perf.md): the CLI asks its UserPromptSubmit hook, the
/// host calls Rust, Rust answers at once, and the answer reaches the CLI. Every leg must be prompt, on every turn: a
/// frame the host queued in the microtasks after its writer drained waited for the next frame (often Rust's 10 s ping).
#[tokio::test]
async fn a_prompt_hook_goes_round_the_host_at_once_on_every_turn() {
    let f = fixture();
    let (config, _logs) = config(&f.home);
    let host = SdkHost::start(config);
    ready(&host, 1).await;
    let session = "77777777-7777-4777-8777-777777777777";
    let mut rx = host.watch_query("q7", Some(session));
    host.request(
        "query.open",
        json!({"q": "q7", "options": f.options(session, &[]), "hooks": {"UserPromptSubmit": [{"callbacks": ["prompt-turn"]}]}, "canUseTool": true}),
    )
    .await
    .unwrap();
    for turn in 0..10 {
        let sent = std::time::Instant::now();
        host.request("query.send", json!({"q": "q7", "message": {"type": "user", "session_id": session, "parent_tool_use_id": null,
            "message": {"role": "user", "content": format!("turn {turn}")}}}))
            .await
            .unwrap();
        let (gen, id, call) = next_call(&mut rx, "the prompt hook").await;
        assert_eq!((call["event"].as_str(), call["name"].as_str()), (Some("UserPromptSubmit"), Some("prompt-turn")));
        let called = sent.elapsed();
        host.reply(gen, "q7", &id, Ok(json!({}))).unwrap();
        let answer = loop {
            let m = next_message(&mut rx, "assistant").await;
            if m["type"] == "assistant" {
                break m;
            }
        };
        loop {
            if next_message(&mut rx, "result").await["type"] == "result" {
                break;
            }
        }
        let said: Value = serde_json::from_str(answer["message"]["content"][0]["text"].as_str().unwrap()).unwrap();
        let hook_ms = said["hookMs"][0].as_u64().expect("the CLI timed its hook");
        let whole = sent.elapsed();
        assert!(
            called < Duration::from_millis(1000) && hook_ms < 1000 && whole < Duration::from_millis(2000),
            "turn {turn}: hook called after {called:?}, answered to the CLI in {hook_ms} ms, turn over after {whole:?}"
        );
    }
    host.request("query.close", json!({"q": "q7"})).await.unwrap();
    host.shutdown().await;
}

/// The answer to `query.close` goes out as soon as the CLI has exited: the reopen that waits for it (a Stop, then the
/// next message) must not wait on anything else. It is sent right after the CLI's `exit` event, which is where the
/// host's writer once left it queued until the next frame.
#[tokio::test]
async fn a_close_is_answered_as_soon_as_the_cli_has_exited() {
    let f = fixture();
    let (config, _logs) = config(&f.home);
    let host = SdkHost::start(config);
    ready(&host, 1).await;
    let session = "88888888-8888-4888-8888-888888888888";
    for round in 0..10 {
        let q = format!("q8-{round}");
        let mut rx = host.watch_query(&q, Some(session));
        host.request("query.open", json!({"q": q, "options": f.options(session, &[])})).await.unwrap();
        host.request("query.send", json!({"q": q, "message": {"type": "user", "session_id": session, "parent_tool_use_id": null,
            "message": {"role": "user", "content": "hi"}}}))
            .await
            .unwrap();
        loop {
            if next_message(&mut rx, "result").await["type"] == "result" {
                break;
            }
        }
        let asked = std::time::Instant::now();
        let closed = host.request("query.close", json!({"q": q, "groupGraceMs": 7000})).await.unwrap();
        let took = asked.elapsed();
        assert_eq!(closed["exited"], true, "{closed}");
        assert!(took < Duration::from_millis(1000), "round {round}: the CLI exits on its input closing, but the close was answered after {took:?}");
    }
    host.shutdown().await;
}

/// A Stop's close (`sigtermAfterMs: 100`, ppm-server's `STOP_SIGTERM_MS`) SIGTERMs a CLI stuck in its turn at 100 ms,
/// where a plain close leaves it to the SDK's SIGTERM at 2 s (`sdk.mjs`, `jXe = 2000`). Either way the CLI exits on
/// its own SIGTERM, inside the group grace. The fake exits 1 ms after SIGTERM and not on its input closing.
#[cfg(unix)]
#[tokio::test]
async fn a_stop_s_close_sigterms_the_cli_at_100_ms_where_the_sdk_waits_2_s() {
    let f = fixture();
    let (config, _logs) = config(&f.home);
    let host = SdkHost::start(config);
    ready(&host, 1).await;
    let mut took = vec![];
    for (q, session, args) in [
        ("q9a", "99999999-9999-4999-8999-99999999999a", json!({"groupGraceMs": 7000, "sigtermAfterMs": 100})),
        ("q9b", "99999999-9999-4999-8999-99999999999b", json!({"groupGraceMs": 7000})),
    ] {
        let _rx = host.watch_query(q, Some(session));
        let opened = host
            .request("query.open", json!({"q": q, "options": f.options(session, &[("FAKE_CLI_TERM_DELAY_MS", "1")]), "canUseTool": true}))
            .await
            .unwrap();
        let pid = opened["pid"].as_u64().unwrap();
        host.request("query.control", json!({"q": q, "method": "initializationResult"})).await.unwrap();
        let mut close = args.clone();
        close["q"] = json!(q);
        let asked = std::time::Instant::now();
        let closed = host.request("query.close", close).await.unwrap();
        took.push(asked.elapsed());
        assert_eq!(closed["exited"], true, "{closed}");
        assert!(f.records().contains(&json!({"exitedOnTerm": pid})), "{q}: the CLI exited on its own SIGTERM");
    }
    assert!(took[0] >= Duration::from_millis(90) && took[0] < Duration::from_millis(1000), "SIGTERM at 100 ms: {:?}", took[0]);
    assert!(took[1] >= Duration::from_millis(1900) && took[1] < Duration::from_millis(3000), "the SDK's own SIGTERM at 2 s: {:?}", took[1]);
    host.shutdown().await;
}
