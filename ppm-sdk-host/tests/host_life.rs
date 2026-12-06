//! The real host (`bun scripts/sdk-host/main.ts`) under the Rust supervisor: hello, env, death and restart, the crash
//! loop, hangs, the RSS recycle, callback binding and interleaving end to end.
#![cfg(unix)]

mod common;
use common::*;
use ppm_sdk_host::{HostError, HostState, QueryEvent, SdkHost};
use serde_json::json;
use std::time::{Duration, Instant};

async fn next_event(rx: &mut tokio::sync::mpsc::UnboundedReceiver<QueryEvent>, secs: u64) -> QueryEvent {
    tokio::time::timeout(Duration::from_secs(secs), rx.recv()).await.expect("event in time").expect("watcher open")
}

async fn spawned_pid(rx: &mut tokio::sync::mpsc::UnboundedReceiver<QueryEvent>) -> u32 {
    loop {
        if let QueryEvent::Spawned { pid, start } = next_event(rx, 10).await {
            assert!(start.is_some(), "start time reported");
            return pid;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn hello_ping_unsupported_ops_and_shutdown() {
    let home = tempfile::tempdir().unwrap();
    let (config, _logs) = config(home.path());
    let host = SdkHost::start(config);
    let pid = ready(&host, 1).await;
    match host.state() {
        HostState::Ready { sdk, bun, .. } => {
            assert_eq!(sdk, ppm_sdk_host::SDK_VERSION);
            assert!(!bun.is_empty());
        }
        other => panic!("{other:?}"),
    }
    let ping = host.request("host.ping", json!({})).await.unwrap();
    assert!(ping["rss"].as_u64().unwrap() > 10_000_000);
    assert_eq!(ping["queries"], 0);
    // Not in this build yet: answered, never hung.
    for op in ["session.delete"] {
        match host.request(op, json!({"q":"x"})).await {
            Err(HostError::Op { code, .. }) => assert_eq!(code, "unsupported", "{op}"),
            other => panic!("{op}: {other:?}"),
        }
    }
    assert_eq!(std::fs::read(home.path().join("sdk-host/bunfig.toml")).unwrap(), b"");
    host.shutdown().await;
    assert_eq!(host.state(), HostState::Stopped);
    assert!(gone_within(pid, 2000).await);
    assert!(matches!(host.request("host.ping", json!({})).await, Err(HostError::Unavailable(_))));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_host_loads_no_bunfig_no_dotenv_and_none_of_the_server_env() {
    let home = tempfile::tempdir().unwrap();
    let fake_home = tempfile::tempdir().unwrap();
    let sdk_dir = home.path().join("sdk-host");
    std::fs::create_dir_all(&sdk_dir).unwrap();
    let poison = "process.env.PPM_PRELOADED = 'POISON';\n";
    for dir in [fake_home.path(), sdk_dir.as_path()] {
        std::fs::write(dir.join(".env"), "ANTHROPIC_API_KEY=POISON_DOTENV\nCLAUDE_CODE_OAUTH_TOKEN=POISON_DOTENV\n").unwrap();
        std::fs::write(dir.join("poison.ts"), poison).unwrap();
    }
    let preload = format!("preload = [\"{}\"]\n", fake_home.path().join("poison.ts").display());
    std::fs::write(fake_home.path().join(".bunfig.toml"), &preload).unwrap();
    std::fs::write(fake_home.path().join("bunfig.toml"), &preload).unwrap();
    std::fs::write(sdk_dir.join("bunfig.toml"), &preload).unwrap();

    // The trap is real: plain `bun` in that folder loads both the .env and the bunfig preload.
    let control = std::process::Command::new("bun")
        .args(["-e", "console.log(process.env.ANTHROPIC_API_KEY, process.env.PPM_PRELOADED)"])
        .current_dir(&sdk_dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", fake_home.path())
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&control.stdout).trim(), "POISON_DOTENV POISON");

    // SAFETY: set once, before this test's host starts; the host's env is cleared whatever the server holds.
    unsafe { std::env::set_var("ANTHROPIC_AUTH_TOKEN", "POISON_SERVER_ENV") };
    let (mut config, _logs) = config(home.path());
    config.extra_env.push(("HOME".into(), fake_home.path().into()));
    let host = SdkHost::start(config);
    ready(&host, 1).await;
    let env = host.request("test.env", json!({})).await.unwrap();
    assert_eq!(env["poisoned"], json!([]), "{env}");
    let keys: Vec<&str> = env["keys"].as_array().unwrap().iter().map(|k| k.as_str().unwrap()).collect();
    for key in &keys {
        // Bun sets NoDefaultCurrentDirectoryInExePath in its own process on every platform.
        let allowed = ["PATH", "HOME", "LANG", "CLAUDE_CONFIG_DIR", "PPM_RS_HOME", "PPM_SDK_HOST_GEN", "PPM_SDK_HOST_TEST_OPS"];
        assert!(
            allowed.contains(key) || *key == "NoDefaultCurrentDirectoryInExePath",
            "unexpected {key} in the host env: {keys:?}"
        );
    }
    // Rust emptied the bunfig it passes, whatever was there.
    assert_eq!(std::fs::read(sdk_dir.join("bunfig.toml")).unwrap(), b"");
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn kill_9_mid_turn_cuts_the_turn_voids_its_calls_sweeps_and_restarts() {
    let home = tempfile::tempdir().unwrap();
    let (config, _logs) = config(home.path());
    let host = SdkHost::start(config);
    let pid1 = ready(&host, 1).await;

    let mut q1 = host.watch_query("q1", Some("s1"));
    host.request("test.fakeQuery", json!({"q":"q1","ignoreTerm":true,"intervalMs":20})).await.unwrap();
    let cli = spawned_pid(&mut q1).await;
    assert!(matches!(next_event(&mut q1, 5).await, QueryEvent::Message(_)));
    assert_eq!(host.clis().session("s1").map(|r| r.pid), Some(cli));

    // A call the SDK waits on, and a request in flight, when the host dies.
    let pending = {
        let host = host.clone();
        tokio::spawn(async move { host.request("test.call", json!({"q":"q1"})).await })
    };
    let call_gen = loop {
        if let QueryEvent::Call { gen, .. } = next_event(&mut q1, 5).await {
            break gen;
        }
    };
    std::fs::create_dir_all(home.path().join("claude-mcp-config")).unwrap();
    std::fs::write(home.path().join("claude-mcp-config/leftover.json"), "{}").unwrap();

    kill9(pid1);
    let died = loop {
        if let QueryEvent::HostDied { gen, message } = next_event(&mut q1, 10).await {
            break (gen, message);
        }
    };
    assert_eq!(died.0, 1);
    assert_eq!(died.1, "Claude host stopped, signal 9; this turn was cut");
    assert!(matches!(pending.await.unwrap(), Err(HostError::HostDied { gen: 1, .. })));

    let pid2 = ready(&host, 2).await;
    assert_ne!(pid1, pid2);
    // A reply naming the dead generation is never sent.
    assert_eq!(host.reply(call_gen, "q1", "any", Ok(json!({"behavior":"allow"}))), Err(HostError::Stale));
    assert!(!home.path().join("claude-mcp-config/leftover.json").exists());
    // The CLI ignores SIGTERM: the sweep waits out its grace (20 s) ...
    assert!(alive(cli));
    // ... but resuming its session kills it first, and only then may a new CLI open.
    let started = Instant::now();
    host.ensure_session_free("s1").await.unwrap();
    assert!(!alive(cli));
    assert!(started.elapsed() < Duration::from_secs(2));
    let mut q2 = host.watch_query("q2", Some("s1"));
    host.request("test.fakeQuery", json!({"q":"q2"})).await.unwrap();
    let cli2 = spawned_pid(&mut q2).await;
    assert_eq!(host.clis().session("s1").map(|r| r.pid), Some(cli2));
    host.shutdown().await;
    assert!(gone_within(cli2, 3000).await, "shutdown closes the queries' CLIs");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dead_host_s_polite_clis_get_sigterm_at_once() {
    let home = tempfile::tempdir().unwrap();
    let (config, _logs) = config(home.path());
    let host = SdkHost::start(config);
    let pid = ready(&host, 1).await;
    let mut q = host.watch_query("q", None);
    host.request("test.fakeQuery", json!({"q":"q"})).await.unwrap();
    let cli = spawned_pid(&mut q).await;
    kill9(pid);
    assert!(gone_within(cli, 2000).await);
    ready(&host, 2).await;
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn five_crashes_in_two_minutes_stop_the_host_until_retry() {
    let home = tempfile::tempdir().unwrap();
    let (config, logs) = config(home.path());
    let host = SdkHost::start(config);
    for gen in 1..=5 {
        ready(&host, gen).await;
        host.request("test.stderr", json!({"line": format!("boom {gen}")})).await.unwrap();
        // The op never answers: the host exits under it, and test ops are not retried.
        assert!(matches!(host.request("test.exit", json!({"code":7})).await, Err(HostError::HostDied { .. })));
    }
    let state = wait_state(&host, 10, |s| matches!(s, HostState::Unavailable { .. })).await;
    let HostState::Unavailable { reason } = state else { unreachable!() };
    assert!(reason.starts_with("Claude is unavailable: the SDK host keeps failing"), "{reason}");
    assert!(reason.contains("boom 5"), "the last stderr lines are shown: {reason}");
    assert!(logs.has("boom 1"));
    match host.request("host.ping", json!({})).await {
        Err(HostError::Unavailable(r)) => assert_eq!(r, reason),
        other => panic!("{other:?}"),
    }
    host.retry();
    ready(&host, 6).await;
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bun_older_than_the_floor_stops_the_host_with_the_fix() {
    let home = tempfile::tempdir().unwrap();
    let (mut config, logs) = config(home.path());
    // The real host reports the Bun it runs on; a floor above any release makes it too old.
    config.bun_floor = (99, 0, 0);
    let host = SdkHost::start(config);
    let state = wait_state(&host, 20, |s| matches!(s, HostState::Unavailable { .. })).await;
    let HostState::Unavailable { reason } = state else { unreachable!() };
    assert!(reason.starts_with("Claude is unavailable: Bun "), "{reason}");
    assert!(reason.contains("is older than 99.0.0") && reason.contains("bun upgrade"), "{reason}");
    assert!(logs.has("is older than 99.0.0"), "the refusal is logged at start");
    match host.request("host.ping", json!({})).await {
        Err(HostError::Unavailable(r)) => assert_eq!(r, reason),
        other => panic!("{other:?}"),
    }
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hung_host_is_killed_after_three_missed_pings() {
    let home = tempfile::tempdir().unwrap();
    let (mut config, logs) = config(home.path());
    config.ping_every = Duration::from_millis(150);
    config.ping_timeout = Duration::from_millis(100);
    let host = SdkHost::start(config);
    ready(&host, 1).await;
    let started = Instant::now();
    let hung = host.request("test.hang", json!({"ms": 20000})).await;
    assert!(matches!(hung, Err(HostError::HostDied { gen: 1, .. })), "{hung:?}");
    assert!(started.elapsed() < Duration::from_secs(5), "detected in {:?}", started.elapsed());
    assert!(logs.has("ping 3 of 3 missed"));
    ready(&host, 2).await;
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_large_rss_recycles_the_host_only_while_no_query_is_live() {
    let home = tempfile::tempdir().unwrap();
    let (mut config, logs) = config(home.path());
    config.ping_every = Duration::from_millis(100);
    config.rss_limit = 1;
    let host = SdkHost::start(config);
    ready(&host, 1).await;
    let mut q = host.watch_query("q", None);
    host.request("test.fakeQuery", json!({"q":"q","intervalMs":1000})).await.unwrap();
    let _ = spawned_pid(&mut q).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(matches!(host.state(), HostState::Ready { gen: 1, .. }), "kept while a query is live");
    host.request("test.closeQuery", json!({"q":"q","graceMs":1000})).await.unwrap();
    host.forget_query("q");
    // Over the limit again at once, so later generations recycle too: any generation after the first will do.
    wait_state(&host, 30, |s| matches!(s, HostState::Ready { gen, .. } if *gen >= 2)).await;
    assert!(logs.has("with no query live: recycling"));
    assert!(!logs.has("keeps failing"));
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reply_settles_only_its_own_call() {
    let home = tempfile::tempdir().unwrap();
    let (config, logs) = config(home.path());
    let host = SdkHost::start(config);
    ready(&host, 1).await;
    let mut q1 = host.watch_query("q1", None);
    let mut q2 = host.watch_query("q2", None);
    let call = |q: &'static str| {
        let host = host.clone();
        tokio::spawn(async move { host.request("test.call", json!({"q": q})).await })
    };
    let first = call("q1");
    let QueryEvent::Call { gen, id, call: frame } = next_event(&mut q1, 5).await else { panic!() };
    assert_eq!(frame["kind"], "canUseTool");
    assert_eq!(host.reply(gen + 1, "q1", &id, Ok(json!({}))), Err(HostError::Stale));
    host.reply(gen, "q1", "not-the-id", Ok(json!({"behavior":"allow"}))).unwrap();
    host.reply(gen, "q2", &id, Ok(json!({"behavior":"allow"}))).unwrap();
    host.reply(gen, "q1", &id, Ok(json!({"behavior":"deny"}))).unwrap();
    assert_eq!(first.await.unwrap().unwrap(), json!({"reply":{"behavior":"deny"}}));
    // Its own reply again: already settled.
    host.reply(gen, "q1", &id, Ok(json!({"behavior":"allow"}))).unwrap();

    // A closed query's call is rejected, and a later reply for it dropped.
    let second = call("q2");
    let QueryEvent::Call { id: id2, .. } = next_event(&mut q2, 5).await else { panic!() };
    host.request("test.closeQuery", json!({"q":"q2"})).await.unwrap();
    assert!(matches!(second.await.unwrap(), Err(HostError::Op { .. })));
    host.reply(gen, "q2", &id2, Ok(json!({"behavior":"allow"}))).unwrap();
    host.request("host.ping", json!({})).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let stale = logs.0.lock().unwrap().iter().filter(|l| l.starts_with("stale reply dropped")).count();
    assert_eq!(stale, 4, "wrong id, wrong q, settled twice, closed query");
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_200_mb_answer_does_not_hold_back_a_running_query() {
    let home = tempfile::tempdir().unwrap();
    let (config, _logs) = config(home.path());
    let host = SdkHost::start(config);
    ready(&host, 1).await;
    let mut q = host.watch_query("b", None);
    let big = {
        let host = host.clone();
        tokio::spawn(async move { host.request("test.burst", json!({"q":"b","bytes":200_000_000,"before":3,"after":3})).await })
    };
    let mut seen = Vec::new();
    while seen.len() < 7 {
        match next_event(&mut q, 30).await {
            QueryEvent::Message(m) => seen.push(m["n"].as_u64().unwrap()),
            QueryEvent::Call { call, .. } => seen.push(call["input"]["n"].as_u64().unwrap()),
            other => panic!("{other:?}"),
        }
        assert!(!big.is_finished(), "frame {} arrived only after the 200 MB answer", seen.len());
    }
    assert_eq!(seen, [1, 2, 3, 4, 5, 6, 7], "one query's frames keep their order");
    let answer = big.await.unwrap().unwrap();
    assert_eq!(answer["pad"].as_str().unwrap().len(), 200_000_000);
    host.shutdown().await;
}

/// Run with `-- --ignored --nocapture`: the RSS and round-trip figures for the step 1 report.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn measure_rss_and_latency() {
    let home = tempfile::tempdir().unwrap();
    let (config, _logs) = config(home.path());
    let host = SdkHost::start(config);
    ready(&host, 1).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let rss = |v: serde_json::Value| v["rss"].as_u64().unwrap() as f64 / 1e6;
    println!("idle host RSS (SDK loaded): {:.1} MB", rss(host.request("host.ping", json!({})).await.unwrap()));
    let mut watchers = Vec::new();
    for n in 0..10 {
        let q = format!("m{n}");
        watchers.push(host.watch_query(&q, None));
        host.request("test.fakeQuery", json!({"q": q, "intervalMs": 1000})).await.unwrap();
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    println!("host RSS with 10 open stand-in queries: {:.1} MB", rss(host.request("host.ping", json!({})).await.unwrap()));
    for (label, payload) in [("ping", None), ("1 KB echo", Some(1_000)), ("1 MB echo", Some(1_000_000)), ("10 MB echo", Some(10_000_000))] {
        let runs = if payload.unwrap_or(0) >= 1_000_000 { 50 } else { 1000 };
        let mut times = Vec::new();
        for _ in 0..runs {
            let started = Instant::now();
            match payload {
                None => host.request("host.ping", json!({})).await.unwrap(),
                Some(n) => host.request("test.echo", json!({"payload": "x".repeat(n)})).await.unwrap(),
            };
            times.push(started.elapsed());
        }
        times.sort();
        let at = |p: f64| times[((times.len() as f64 * p) as usize).min(times.len() - 1)];
        println!("{label} round trip over {runs}: p50 {:?}, p99 {:?}", at(0.5), at(0.99));
    }
    host.shutdown().await;
}
