//! Shared by the tests that run the real host: `bun` on PATH and `@anthropic-ai/claude-agent-sdk` resolvable from
//! `scripts/sdk-host/` (the checkout's `node_modules`).
#![allow(dead_code)]

use ppm_sdk_host::{Config, HostState, SdkHost};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub fn script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scripts/sdk-host/main.ts")
}

pub struct Logs(pub Arc<Mutex<Vec<String>>>);

impl Logs {
    pub fn has(&self, needle: &str) -> bool {
        self.0.lock().unwrap().iter().any(|l| l.contains(needle))
    }
}

/// A test config: test ops on, quick backoff, the given home.
pub fn config(home: &std::path::Path) -> (Config, Logs) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
    let mut config = Config::new(script(), home.to_path_buf());
    config.test_ops = true;
    config.backoff = vec![Duration::from_millis(100)];
    config.log = Arc::new(move |line: &str| sink.lock().unwrap().push(line.to_owned()));
    (config, Logs(lines))
}

/// Waits until `pred` holds for the host's state, or panics after `secs`.
pub async fn wait_state(host: &SdkHost, secs: u64, pred: impl Fn(&HostState) -> bool) -> HostState {
    let mut states = host.states();
    let found = tokio::time::timeout(Duration::from_secs(secs), async {
        loop {
            let state = states.borrow_and_update().clone();
            if pred(&state) {
                return state;
            }
            states.changed().await.unwrap();
        }
    })
    .await;
    found.unwrap_or_else(|_| panic!("state not reached in {secs}s; now {:?}", host.state()))
}

pub async fn ready(host: &SdkHost, gen: u64) -> u32 {
    match wait_state(host, 30, |s| matches!(s, HostState::Ready { gen: g, .. } if *g == gen)).await {
        HostState::Ready { pid, .. } => pid,
        _ => unreachable!(),
    }
}

pub fn kill9(pid: u32) {
    // SAFETY: plain kill(2).
    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
}

pub fn alive(pid: u32) -> bool {
    ppm_sdk_host::proc::start_time(pid).is_some()
}

pub async fn gone_within(pid: u32, ms: u64) -> bool {
    for _ in 0..ms / 20 {
        if !alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    !alive(pid)
}
