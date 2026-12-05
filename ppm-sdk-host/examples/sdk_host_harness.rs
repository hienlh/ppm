//! Drives the SDK host supervisor for `tests/contracts/p16-sdk-host-life.mjs`: JSON commands on stdin, JSON events
//! on stdout, one per line. Step 1 has no chat wired to the host yet, so a "turn" here is the host's `test.fakeQuery`
//! stand-in (a CLI-like child in its own process group) and a cut turn is what a chat would show.
//!
//! Commands: `{"cmd":"start","home":…,"script":…,"sweepGraceMs":…,"backoffMs":…,"crashLimit":…}`,
//! `{"cmd":"turn","q":…,"session":…,"ignoreTerm":…}`, `{"cmd":"request","op":…,"args":…}`, `{"cmd":"retry"}`,
//! `{"cmd":"shutdown"}`. Events: `state`, `spawned`, `turnError`, `result`, `error`.

use ppm_sdk_host::{Config, HostState, QueryEvent, SdkHost};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};

fn emit(event: Value) {
    println!("{event}");
}

fn state_json(state: &HostState) -> Value {
    match state {
        HostState::Starting { gen } => json!({"ev":"state","state":"starting","gen":gen}),
        HostState::Ready { gen, pid, sdk, bun } => json!({"ev":"state","state":"ready","gen":gen,"pid":pid,"sdk":sdk,"bun":bun}),
        HostState::Restarting { died, delay } => json!({"ev":"state","state":"restarting","died":died,"delayMs":delay.as_millis() as u64}),
        HostState::Unavailable { reason } => json!({"ev":"state","state":"unavailable","reason":reason}),
        HostState::Stopped => json!({"ev":"state","state":"stopped"}),
    }
}

#[tokio::main]
async fn main() {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut host: Option<SdkHost> = None;
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(cmd) = serde_json::from_str::<Value>(&line) else {
            emit(json!({"ev":"error","message":"not JSON"}));
            continue;
        };
        match (cmd["cmd"].as_str().unwrap_or_default(), host.clone()) {
            ("start", None) => {
                let mut config = Config::new(
                    PathBuf::from(cmd["script"].as_str().unwrap_or_default()),
                    PathBuf::from(cmd["home"].as_str().unwrap_or_default()),
                );
                config.test_ops = true;
                if let Some(ms) = cmd["sweepGraceMs"].as_u64() {
                    config.sweep_grace = Duration::from_millis(ms);
                }
                if let Some(list) = cmd["backoffMs"].as_array() {
                    config.backoff = list.iter().filter_map(Value::as_u64).map(Duration::from_millis).collect();
                }
                if let Some(n) = cmd["crashLimit"].as_u64() {
                    config.crash_limit = n as usize;
                }
                config.log = Arc::new(|line| eprintln!("[sdk-host] {line}"));
                let started = SdkHost::start(config);
                let mut states = started.states();
                tokio::spawn(async move {
                    loop {
                        emit(state_json(&states.borrow_and_update().clone()));
                        if states.changed().await.is_err() {
                            return;
                        }
                    }
                });
                host = Some(started);
            }
            ("turn", Some(host)) => {
                let q = cmd["q"].as_str().unwrap_or_default().to_owned();
                let session = cmd["session"].as_str().map(str::to_owned);
                tokio::spawn(async move {
                    // What a chat turn does first (§3): the session's previous CLI must be gone.
                    if let Some(session) = &session {
                        if let Err(e) = host.ensure_session_free(session).await {
                            emit(json!({"ev":"turnError","q":q,"message":e.to_string()}));
                            return;
                        }
                    }
                    let mut events = host.watch_query(&q, session.as_deref());
                    let args = json!({"q":q,"ignoreTerm":cmd["ignoreTerm"].as_bool().unwrap_or(false),"intervalMs":200});
                    if let Err(e) = host.request("test.fakeQuery", args).await {
                        emit(json!({"ev":"turnError","q":q,"message":e.to_string()}));
                        return;
                    }
                    while let Some(event) = events.recv().await {
                        match event {
                            QueryEvent::Spawned { pid, start } => emit(json!({"ev":"spawned","q":q,"pid":pid,"start":start})),
                            QueryEvent::HostDied { gen, message } => {
                                emit(json!({"ev":"turnError","q":q,"gen":gen,"message":message}));
                                return;
                            }
                            QueryEvent::Exit { code, signal } => {
                                emit(json!({"ev":"exit","q":q,"code":code,"signal":signal}));
                                return;
                            }
                            _ => {}
                        }
                    }
                });
            }
            ("request", Some(host)) => {
                let op = cmd["op"].as_str().unwrap_or_default().to_owned();
                let args = cmd.get("args").cloned().unwrap_or(json!({}));
                let id = cmd.get("id").cloned().unwrap_or(Value::Null);
                tokio::spawn(async move {
                    match host.request(&op, args).await {
                        Ok(result) => emit(json!({"ev":"result","id":id,"ok":true,"result":result})),
                        Err(e) => emit(json!({"ev":"result","id":id,"ok":false,"error":e.to_string()})),
                    }
                });
            }
            ("retry", Some(host)) => host.retry(),
            ("shutdown", Some(host)) => {
                host.shutdown().await;
                emit(json!({"ev":"shutdown"}));
            }
            (other, _) => emit(json!({"ev":"error","message":format!("cannot {other} now")})),
        }
    }
}
