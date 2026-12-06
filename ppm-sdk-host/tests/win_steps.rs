//! Windows only: steps 1, 4 and 6 of docs/design/sdk-host.md §6 on the Windows VM (the step 8 row), through the real
//! host and the pinned SDK. Step 1: hello, ping, an empty bunfig, a host that exits or hangs restarted at the next
//! generation, one killed from outside likewise, shutdown. Step 4: a turn whose CLI asks `canUseTool` and a PreToolUse
//! hook through the host's calls, the MCP servers handed over in a file and never on the command line, the close
//! answered once the CLI has exited. Step 6: `mcpServerStatus`, `supportedCommands`, `reconnectMcpServer` and
//! `mcpAuthenticate` through `query.control`. The CLI is `fake-claude-cli.ts`, which speaks the CLI's control
//! protocol; the SDK runs it with Bun.
//!
//! Skipped unless these are set (paths on the Windows machine):
//!   PPM_WIN_E2E_BUN     a bun.exe ≥ 1.4.4, whose folder is also put first on the CLI's PATH
//!   PPM_WIN_E2E_SCRIPT  scripts\sdk-host\main.ts, with the pinned SDK in node_modules above it
//!   PPM_WIN_E2E_FAKE    ppm-sdk-host\tests\fake-claude-cli.ts
#![cfg(windows)]

use ppm_sdk_host::{proc, Config, HostError, HostState, QueryEvent, SdkHost};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedReceiver;

struct E2e {
    bun: PathBuf,
    script: PathBuf,
    fake: PathBuf,
}

fn e2e() -> Option<E2e> {
    let var = |k: &str| std::env::var_os(k).map(PathBuf::from);
    Some(E2e { bun: var("PPM_WIN_E2E_BUN")?, script: var("PPM_WIN_E2E_SCRIPT")?, fake: var("PPM_WIN_E2E_FAKE")? })
}

fn alive(pid: u32) -> bool {
    proc::start_time(pid).is_some()
}

async fn gone_within(pid: u32, ms: u64) -> bool {
    let until = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < until {
        if !alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    !alive(pid)
}

fn config(e: &E2e, home: &Path) -> (Config, Arc<Mutex<Vec<String>>>) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
    let mut config = Config::new(e.script.clone(), home.to_path_buf());
    config.bun = e.bun.clone();
    config.test_ops = true;
    config.backoff = vec![Duration::from_millis(200)];
    config.log = Arc::new(move |line: &str| sink.lock().unwrap().push(line.to_owned()));
    (config, lines)
}

async fn ready(host: &SdkHost, gen: u64) -> u32 {
    let mut states = host.states();
    let found = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let HostState::Ready { gen: g, pid, .. } = *states.borrow_and_update() {
                if g == gen {
                    return pid;
                }
            }
            states.changed().await.unwrap();
        }
    })
    .await;
    found.unwrap_or_else(|_| panic!("generation {gen} not ready; now {:?}", host.state()))
}

#[tokio::test(flavor = "multi_thread")]
async fn step1_hello_ping_restarts_and_shutdown() {
    let Some(e) = e2e() else { return eprintln!("skipped: PPM_WIN_E2E_* not set") };
    let home = tempfile::tempdir().unwrap();
    let (mut config, logs) = config(&e, home.path());
    config.ping_every = Duration::from_millis(150);
    config.ping_timeout = Duration::from_millis(100);
    let host = SdkHost::start(config);
    let pid = ready(&host, 1).await;
    match host.state() {
        HostState::Ready { sdk, bun, .. } => {
            assert_eq!(sdk, ppm_sdk_host::SDK_VERSION);
            assert!(ppm_sdk_host::host::bun_too_old(&bun, ppm_sdk_host::host::BUN_FLOOR).is_none(), "Bun {bun}");
        }
        other => panic!("{other:?}"),
    }
    let ping = host.request("host.ping", json!({})).await.unwrap();
    assert!(ping["rss"].as_u64().unwrap() > 10_000_000, "{ping}");
    assert_eq!(std::fs::read(home.path().join("sdk-host/bunfig.toml")).unwrap(), b"");

    // A host that exits is started again at the next generation.
    assert!(matches!(host.request("test.exit", json!({"code": 7})).await, Err(HostError::HostDied { gen: 1, .. })));
    assert!(gone_within(pid, 5000).await, "the dead host's process is gone");
    let pid = ready(&host, 2).await;

    // A hung one is killed after three missed pings.
    let started = Instant::now();
    let hung = host.request("test.hang", json!({"ms": 20000})).await;
    assert!(matches!(hung, Err(HostError::HostDied { gen: 2, .. })), "{hung:?}");
    assert!(started.elapsed() < Duration::from_secs(5), "detected in {:?}", started.elapsed());
    assert!(logs.lock().unwrap().iter().any(|l| l.contains("ping 3 of 3 missed")));
    assert!(gone_within(pid, 5000).await, "the hung host was killed");
    let pid = ready(&host, 3).await;

    // One ended from outside (TerminateProcess) likewise.
    let killed = std::process::Command::new("taskkill").args(["/F", "/PID", &pid.to_string()]).output().unwrap();
    assert!(killed.status.success(), "{killed:?}");
    let pid = ready(&host, 4).await;

    host.shutdown().await;
    assert_eq!(host.state(), HostState::Stopped);
    assert!(gone_within(pid, 3000).await);
    assert!(matches!(host.request("host.ping", json!({})).await, Err(HostError::Unavailable(_))));
}

struct Turn {
    _dir: tempfile::TempDir,
    home: PathBuf,
    project: PathBuf,
    log: PathBuf,
}

fn turn_dirs() -> Turn {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("ppm");
    let project = dir.path().join("project");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    let log = dir.path().join("cli.log");
    Turn { home, project, log, _dir: dir }
}

impl Turn {
    /// A chat's options (TS `buildQueryOptions`, trimmed to what the fake reads), with Windows' env.
    fn options(&self, e: &E2e, session: &str) -> Value {
        let bun_dir = e.bun.parent().unwrap().to_string_lossy().into_owned();
        let path = format!("{bun_dir};{}", std::env::var("PATH").unwrap_or_default());
        let mut env = json!({"PATH": path, "FAKE_CLI_LOG": self.log, "USERPROFILE": self.home,
            "ANTHROPIC_API_KEY": "", "CLAUDE_CODE_OAUTH_TOKEN": "", "ANTHROPIC_BASE_URL": "", "ANTHROPIC_AUTH_TOKEN": ""});
        for k in ["SystemRoot", "TEMP", "TMP", "APPDATA", "LOCALAPPDATA"] {
            if let Ok(v) = std::env::var(k) {
                env[k] = json!(v);
            }
        }
        json!({"pathToClaudeCodeExecutable": e.fake, "executable": "bun", "sessionId": session, "cwd": self.project,
            "env": env, "settingSources": ["user", "project"], "settings": {"permissions": {"allow": [], "deny": []}},
            "allowedTools": [], "permissionMode": "default", "allowDangerouslySkipPermissions": false,
            "includePartialMessages": true,
            "mcpServers": {"ppm-tabs": {"type": "http", "url": "http://127.0.0.1:9/mcp", "headers": {"Authorization": "Bearer SECRET-TOKEN"}}}})
    }

    fn records(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.log).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }
}

async fn next(rx: &mut UnboundedReceiver<QueryEvent>, what: &str) -> QueryEvent {
    tokio::time::timeout(Duration::from_secs(30), rx.recv())
        .await
        .unwrap_or_else(|_| panic!("no event while waiting for {what}"))
        .unwrap_or_else(|| panic!("watcher closed while waiting for {what}"))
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

async fn next_message_of(rx: &mut UnboundedReceiver<QueryEvent>, kind: &str) -> Value {
    loop {
        match next(rx, kind).await {
            QueryEvent::Message(m) if m["type"] == kind => return m,
            QueryEvent::Message(_) | QueryEvent::Stderr(_) | QueryEvent::Spawned { .. } => continue,
            other => panic!("{kind}: unexpected {other:?}"),
        }
    }
}

async fn open(host: &SdkHost, e: &E2e, t: &Turn, q: &str, session: &str) -> u32 {
    let opened = host
        .request("query.open", json!({"q": q, "options": t.options(e, session),
            "hooks": {"PreToolUse": [{"callbacks": ["approve-write"]}]}, "canUseTool": true, "stderr": true}))
        .await
        .unwrap();
    let pid = opened["pid"].as_u64().unwrap_or_else(|| panic!("query.open answers the CLI's pid: {opened}")) as u32;
    assert!(alive(pid));
    let init = host.request("query.control", json!({"q": q, "method": "initializationResult"})).await.unwrap();
    assert_eq!(init["value"]["fake"], true, "the CLI's initialize answer: {init}");
    pid
}

#[tokio::test(flavor = "multi_thread")]
async fn step4_a_turn_goes_round_the_host_and_its_close_waits_for_the_cli() {
    let Some(e) = e2e() else { return eprintln!("skipped: PPM_WIN_E2E_* not set") };
    let t = turn_dirs();
    let (config, _logs) = config(&e, &t.home);
    let host = SdkHost::start(config);
    ready(&host, 1).await;
    let session = "44444444-4444-4444-8444-444444444444";
    let mut rx = host.watch_query("q4", Some(session));
    let pid = open(&host, &e, &t, "q4", session).await;
    assert_eq!(host.clis().session(session).map(|r| r.pid), Some(pid), "the spawn is recorded under its session");

    let started = t.records().into_iter().find(|r| r.get("argv").is_some()).expect("the fake recorded its start");
    let argv: Vec<String> = serde_json::from_value(started["argv"].clone()).unwrap();
    assert!(!argv.iter().any(|a| a.contains("SECRET-TOKEN")), "no token on argv: {argv:?}");
    let at = argv.iter().position(|a| a == "--mcp-config").expect("--mcp-config");
    assert!(Path::new(&argv[at + 1]).starts_with(t.home.join("claude-mcp-config")), "{argv:?}");
    assert_eq!(started["mcpConfig"]["mcpServers"]["ppm-tabs"]["headers"]["Authorization"], "Bearer SECRET-TOKEN");
    let until = Instant::now() + Duration::from_secs(2);
    while Path::new(&argv[at + 1]).exists() && Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!Path::new(&argv[at + 1]).exists(), "the MCP config file is deleted after initialize");
    assert!(started["env"].get("PPM_SDK_HOST_GEN").is_none(), "the host's own env never reaches the CLI");

    host.request("query.send", json!({"q": "q4", "message": {"type": "user", "session_id": session, "parent_tool_use_id": null,
        "message": {"role": "user", "content": "tool"}}}))
        .await
        .unwrap();
    let (gen, id, call) = next_call(&mut rx, "canUseTool").await;
    assert_eq!((call["kind"].as_str(), call["tool"].as_str()), (Some("canUseTool"), Some("Bash")), "{call}");
    host.reply(gen, "q4", &id, Ok(json!({"behavior": "allow", "updatedInput": {"command": "dir"}}))).unwrap();
    let (gen, id, call) = next_call(&mut rx, "hook").await;
    assert_eq!((call["event"].as_str(), call["name"].as_str()), (Some("PreToolUse"), Some("approve-write")), "{call}");
    host.reply(gen, "q4", &id, Ok(json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "allow"}}))).unwrap();
    let answer = next_message_of(&mut rx, "assistant").await;
    let said: Value = serde_json::from_str(answer["message"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(said["replies"][0]["response"]["updatedInput"], json!({"command": "dir"}));
    assert_eq!(said["replies"][1]["response"]["hookSpecificOutput"]["permissionDecision"], "allow");
    next_message_of(&mut rx, "result").await;

    let closed = host.request("query.close", json!({"q": "q4"})).await.unwrap();
    assert_eq!(closed["exited"], true, "{closed}");
    assert!(gone_within(pid, 3000).await, "the CLI is gone once the close is answered");
    assert!(host.clis().session(session).is_none(), "the exit clears the record");
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn step6_mcp_sign_in_status_and_slash_commands_through_control() {
    let Some(e) = e2e() else { return eprintln!("skipped: PPM_WIN_E2E_* not set") };
    let t = turn_dirs();
    let (config, _logs) = config(&e, &t.home);
    let host = SdkHost::start(config);
    ready(&host, 1).await;
    let session = "66666666-6666-4666-8666-666666666666";
    let _rx = host.watch_query("q6", Some(session));
    let pid = open(&host, &e, &t, "q6", session).await;

    let control = |method: &'static str, args: Value| {
        let host = host.clone();
        async move { host.request("query.control", json!({"q": "q6", "method": method, "args": args})).await }
    };
    let status = control("mcpServerStatus", json!([])).await.unwrap();
    assert_eq!(status["value"][0]["name"], "fake-mcp", "{status}");
    assert_eq!(status["value"][0]["status"], "needs-auth", "{status}");
    let commands = control("supportedCommands", json!([])).await.unwrap();
    assert!(commands["value"].as_array().unwrap().iter().any(|c| c["name"] == "fake-command"), "{commands}");
    let auth = control("mcpAuthenticate", json!(["fake-mcp"])).await.unwrap();
    assert_eq!(auth["value"]["authUrl"], "https://auth.example/authorize", "{auth}");
    control("reconnectMcpServer", json!(["fake-mcp"])).await.unwrap();
    let asked: Vec<String> = t.records().iter().filter_map(|r| r["mcp"]["subtype"].as_str().map(str::to_owned)).collect();
    assert_eq!(asked, ["mcp_status", "mcp_authenticate", "mcp_reconnect"], "what reached the CLI");

    let closed = host.request("query.close", json!({"q": "q6"})).await.unwrap();
    assert_eq!(closed["exited"], true, "{closed}");
    assert!(gone_within(pid, 3000).await);
    host.shutdown().await;
}
