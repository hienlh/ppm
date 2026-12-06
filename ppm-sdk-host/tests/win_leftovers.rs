//! Windows only: what a host-run Claude CLI started outlives the CLI when Windows ends the CLI by TerminateProcess
//! (the SDK's SIGTERM, the host's grace kill) or when it dies with the host. Measured on the Windows VM for step 8
//! (docs/design/sdk-host.md §6): a stdio MCP server started as `cmd /c <program>` survived both. These tests check that
//! the supervisor ends such leftovers, as TS's `cli-leftover-reaper.ts` does.
//!
//! `leftovers_of_a_killed_root_are_reaped` needs nothing. The two end-to-end tests run the real host, SDK and CLI and
//! are skipped unless these are set (paths on the Windows machine):
//!   PPM_WIN_E2E_BUN     a bun.exe ≥ 1.4.4
//!   PPM_WIN_E2E_SCRIPT  scripts\sdk-host\main.ts, with the pinned SDK in node_modules above it
//!   PPM_WIN_E2E_CLAUDE  a claude.exe
//!   PPM_WIN_E2E_STUB    a script that stays up after its stdin closes, run as `cmd /c <bun> <stub> <pid file>`
#![cfg(windows)]

use ppm_sdk_host::{proc, Config, HostState, SdkHost};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn alive(pid: u32) -> bool {
    proc::start_time(pid).is_some()
}

fn wait_until(secs: u64, mut pred: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < until {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    pred()
}

#[test]
fn leftovers_of_a_killed_root_are_reaped() {
    // root cmd → cmd → ping: the inner two stand for `cmd /c npx …` and its node.
    let mut root = Command::new("cmd.exe")
        .args(["/c", "cmd.exe /c ping -n 120 127.0.0.1 >nul"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = root.id();
    let start = proc::start_time(pid);
    let mut found = Vec::new();
    assert!(wait_until(10, || {
        found = proc::leftovers(pid, start.as_deref());
        found.len() >= 2
    }), "the inner cmd and ping are found: {found:?}");
    // Not the CLI any more (another start time): nothing is read.
    assert!(proc::leftovers(pid, Some("1")).is_empty());
    root.kill().unwrap();
    root.wait().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(found.iter().all(|l| alive(l.pid)), "Windows leaves them running when the root is ended");
    assert_eq!(proc::reap(&found), found.len());
    assert!(wait_until(5, || found.iter().all(|l| !alive(l.pid))), "reaped");
    // A second reap finds nothing of theirs (and touches no reused pid).
    assert_eq!(proc::reap(&found), 0);
}

struct E2e {
    bun: PathBuf,
    script: PathBuf,
    claude: PathBuf,
    stub: PathBuf,
}

fn e2e() -> Option<E2e> {
    let var = |k: &str| std::env::var_os(k).map(PathBuf::from);
    Some(E2e { bun: var("PPM_WIN_E2E_BUN")?, script: var("PPM_WIN_E2E_SCRIPT")?, claude: var("PPM_WIN_E2E_CLAUDE")?, stub: var("PPM_WIN_E2E_STUB")? })
}

/// The host, its log lines and the leftovers it handed to `track_leftovers` (the server records them where a stop or
/// upgrade within the 3 s grace still reaps them).
fn start(e: &E2e, home: &Path) -> (SdkHost, Arc<Mutex<Vec<String>>>, Arc<Mutex<Vec<u32>>>) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
    let tracked = Arc::new(Mutex::new(Vec::new()));
    let track_sink = tracked.clone();
    let mut config = Config::new(e.script.clone(), home.to_path_buf());
    config.bun = e.bun.clone();
    config.test_ops = true;
    config.ping_every = Duration::from_millis(500);
    config.backoff = vec![Duration::from_millis(200)];
    config.log = Arc::new(move |line: &str| sink.lock().unwrap().push(line.to_owned()));
    config.track_leftovers = Some(Arc::new(move |leftovers: &[proc::Leftover]| {
        track_sink.lock().unwrap().extend(leftovers.iter().map(|l| l.pid));
    }));
    (SdkHost::start(config), lines, tracked)
}

async fn ready(host: &SdkHost) {
    let mut states = host.states();
    tokio::time::timeout(Duration::from_secs(30), async {
        while !matches!(*states.borrow_and_update(), HostState::Ready { .. }) {
            states.changed().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("host not ready: {:?}", host.state()));
}

/// Opens a query whose CLI starts the stub MCP server; answers the stub's pid once it is up.
async fn open_with_mcp(host: &SdkHost, e: &E2e, home: &Path, q: &str) -> u32 {
    let pids = home.join(format!("{q}-stub.jsonl"));
    let work = home.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let env: serde_json::Map<String, serde_json::Value> = ["PATH", "USERPROFILE", "SystemRoot", "TEMP", "APPDATA", "LOCALAPPDATA"]
        .iter()
        .filter_map(|k| Some((k.to_string(), json!(std::env::var(k).ok()?))))
        .chain([
            ("CLAUDE_CONFIG_DIR".to_owned(), json!(home.join("claude"))),
            ("ANTHROPIC_API_KEY".to_owned(), json!("sk-ant-test-not-a-key")),
            ("ANTHROPIC_BASE_URL".to_owned(), json!("http://127.0.0.1:9")),
            ("DISABLE_AUTOUPDATER".to_owned(), json!("1")),
        ])
        .collect();
    let _events = host.watch_query(q, None);
    let opened = host
        .request(
            "query.open",
            json!({
                "q": q,
                "options": {
                    "pathToClaudeCodeExecutable": e.claude,
                    "cwd": work,
                    "settingSources": [],
                    "env": env,
                    "mcpServers": {"probe": {"type": "stdio", "command": "cmd", "args": ["/c", e.bun, e.stub, pids]}},
                },
                "hooks": {},
                "groupGraceMs": 7000,
            }),
        )
        .await
        .unwrap();
    assert!(opened["pid"].as_u64().is_some(), "{opened}");
    let stub = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(text) = std::fs::read_to_string(&pids) {
                if let Some(pid) = text.lines().find_map(|l| serde_json::from_str::<serde_json::Value>(l).ok()?["pid"].as_u64()) {
                    return pid as u32;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the CLI started the MCP server");
    // Its ping snapshot (every 500 ms here) has seen the MCP server.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    stub
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cli_ended_at_its_close_leaves_no_mcp_server_running() {
    let Some(e) = e2e() else { return eprintln!("skipped: PPM_WIN_E2E_* not set") };
    let home = tempfile::tempdir().unwrap();
    let (host, logs, tracked) = start(&e, home.path());
    ready(&host).await;
    let stub = open_with_mcp(&host, &e, home.path(), "q1").await;
    // A grace of 0: the host ends the CLI with TerminateProcess at once (what the SDK's SIGTERM or the grace kill
    // does to a CLI that does not stop), which by itself leaves the MCP server running.
    let closed = host.request("query.close", json!({"q": "q1", "groupGraceMs": 0})).await.unwrap();
    assert_eq!(closed["exited"], true, "{closed}");
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert!(alive(stub), "still running right after the close: the reap waits its 3 s grace");
    assert!(tracked.lock().unwrap().contains(&stub), "handed to the server before the grace: {:?}", tracked.lock().unwrap());
    assert!(wait_until(10, || !alive(stub)), "the MCP server was reaped; logs: {:?}", logs.lock().unwrap());
    assert!(logs.lock().unwrap().iter().any(|l| l.contains("a stopped Claude CLI left running")));
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cli_that_died_with_the_host_leaves_no_mcp_server_running() {
    let Some(e) = e2e() else { return eprintln!("skipped: PPM_WIN_E2E_* not set") };
    let home = tempfile::tempdir().unwrap();
    let (host, logs, tracked) = start(&e, home.path());
    ready(&host).await;
    let stub = open_with_mcp(&host, &e, home.path(), "q2").await;
    // The host dies under it; Bun ends the CLI, whose MCP server would run on.
    let _ = host.request("test.exit", json!({"code": 9})).await;
    assert!(wait_until(15, || !alive(stub)), "the MCP server was reaped; logs: {:?}", logs.lock().unwrap());
    assert!(tracked.lock().unwrap().contains(&stub), "handed to the server before the grace: {:?}", tracked.lock().unwrap());
    host.shutdown().await;
}
