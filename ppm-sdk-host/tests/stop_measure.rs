//! The Stop measurement of docs/design/sdk-host-stop-measure.md, through the real host instead of the SDK alone:
//! the real Claude CLI against the fake API (`docs/design/sdk-host-stop-measure/fake-api.ts`), a turn stopped 1 s in
//! with `query.close` as ppm-server sends it, then the next message resumed once the close is answered (Rust's
//! `wait_for_close` and the no-overlap rule). Writes each run's transcript for `norm.py`.
//!
//! Ignored: it needs the CLI and the fake. Run with
//! `STOPM_CLI=<claude> STOPM_API=http://127.0.0.1:8433 STOPM_SCENARIO=<stream|tool> STOPM_OUT=<dir> STOPM_RUNS=3
//! cargo test -p ppm-sdk-host --test stop_measure -- --ignored`, the fake started with that scenario, from a shell
//! with no Claude session in its environment (the CLI's own env is built here from scratch).
#![cfg(unix)]

mod common;

use common::{config, ready};
use ppm_sdk_host::{QueryEvent, SdkHost};
use serde_json::{json, Value};
use std::path::Path;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedReceiver;

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"))
}

fn options(cli: &str, api: &str, home: &Path, project: &Path, session: Option<&str>, resume: Option<&str>) -> Value {
    let mut o = json!({
        "pathToClaudeCodeExecutable": cli, "cwd": project, "model": "claude-sonnet-4-5",
        "permissionMode": "bypassPermissions", "allowDangerouslySkipPermissions": true,
        "settingSources": [], "includePartialMessages": true,
        "env": {"PATH": "/usr/bin:/bin", "HOME": home, "CLAUDE_CONFIG_DIR": home.join(".claude"),
            "ANTHROPIC_API_KEY": "sk-ant-api03-fake-stopmeasure", "ANTHROPIC_BASE_URL": api,
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1", "DISABLE_AUTOUPDATER": "1"},
    });
    if let Some(s) = session {
        o["sessionId"] = json!(s);
    }
    if let Some(s) = resume {
        o["resume"] = json!(s);
    }
    o
}

fn user(session: &str, text: &str) -> Value {
    json!({"type": "user", "session_id": session, "parent_tool_use_id": null, "message": {"role": "user", "content": text}})
}

async fn message(rx: &mut UnboundedReceiver<QueryEvent>) -> Option<Value> {
    loop {
        match tokio::time::timeout(Duration::from_secs(60), rx.recv()).await.expect("no event in 60 s")? {
            QueryEvent::Message(m) => return Some(m),
            _ => continue,
        }
    }
}

#[tokio::test]
#[ignore]
async fn stop_mid_turn_with_the_real_cli() {
    let (cli, api, scenario, out) = (env("STOPM_CLI"), env("STOPM_API"), env("STOPM_SCENARIO"), env("STOPM_OUT"));
    let runs: usize = std::env::var("STOPM_RUNS").ok().and_then(|n| n.parse().ok()).unwrap_or(1);
    std::fs::create_dir_all(&out).unwrap();
    for n in 1..=runs {
        // (i) the SDK's own SIGTERM at 2 s; (ii) ppm-server's Stop, the host's at 100 ms.
        for (case, close) in [("host2s", json!({"groupGraceMs": 7000})), ("host100", json!({"groupGraceMs": 7000, "sigtermAfterMs": 100}))] {
            let dir = tempfile::tempdir().unwrap();
            let (ppm, home, project) = (dir.path().join("ppm"), dir.path().join("home"), dir.path().join("project"));
            for d in [&ppm, &home, &project] {
                std::fs::create_dir_all(d).unwrap();
            }
            let (config, _logs) = config(&ppm);
            let host = SdkHost::start(config);
            ready(&host, 1).await;
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let session = format!("{:08x}-0000-4000-8000-{:012x}", (nanos >> 48) as u32, nanos as u64 & 0xffff_ffff_ffff);

            let mut rx = host.watch_query("first", Some(&session));
            host.request("query.open", json!({"q": "first", "options": options(&cli, &api, &home, &project, Some(&session), None)})).await.unwrap();
            host.request("query.send", json!({"q": "first", "message": user(&session, "FIRST: please answer slowly")})).await.unwrap();
            // Mid-stream (the first text delta) or mid-tool (the Bash call), then 1 s.
            loop {
                let m = message(&mut rx).await.expect("the first query ended before the stop point");
                let streaming = m["type"] == "stream_event" && m["event"]["delta"]["type"] == "text_delta";
                let tool = m["type"] == "assistant" && m["message"]["content"].as_array().is_some_and(|c| c.iter().any(|b| b["type"] == "tool_use"));
                if (scenario == "stream" && streaming) || (scenario == "tool" && tool) {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
            let stopped = Instant::now();
            let mut args = close.clone();
            args["q"] = json!("first");
            let closed = host.request("query.close", args).await.unwrap();
            host.ensure_session_free(&session).await.unwrap();
            let waited = stopped.elapsed();

            let mut rx2 = host.watch_query("second", Some(&session));
            host.request("query.open", json!({"q": "second", "options": options(&cli, &api, &home, &project, None, Some(&session))})).await.unwrap();
            host.request("query.send", json!({"q": "second", "message": user(&session, "SECOND: go on")})).await.unwrap();
            loop {
                let m = message(&mut rx2).await.expect("the second query ended before its result");
                if m["type"] == "result" {
                    break;
                }
            }
            let to_result = stopped.elapsed();
            host.request("query.close", json!({"q": "second"})).await.unwrap();
            host.shutdown().await;
            tokio::time::sleep(Duration::from_millis(300)).await;

            let projects = home.join(".claude/projects");
            let file = std::fs::read_dir(&projects).unwrap().flatten().map(|d| d.path().join(format!("{session}.jsonl"))).find(|p| p.is_file()).expect("transcript");
            let lines: Vec<Value> = std::fs::read_to_string(file).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
            let report = json!({"kase": case, "scenario": scenario, "waitBeforeOpen": waited.as_millis() as u64,
                "stopToSecondResult": to_result.as_millis() as u64, "firstExit": closed, "transcripts": [{"lines": lines}]});
            std::fs::write(Path::new(&out).join(format!("{case}-{scenario}-{n}.json")), serde_json::to_string(&report).unwrap()).unwrap();
            println!("{case} {scenario} #{n}: wait before the next open {} ms, Stop to the next result {} ms, first CLI {closed}", waited.as_millis(), to_result.as_millis());
        }
    }
}
