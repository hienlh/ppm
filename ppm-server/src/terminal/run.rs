use crate::{
    api::{self, bad, Reply},
    Server,
};
use axum::{
    extract::{Path, State},
    Json,
};
use serde_json::{json, Value};
use std::{
    os::fd::OwnedFd,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::io::AsyncReadExt;
struct RunTree {
    pid: u32,
    handle: Option<OwnedFd>,
}
// A namespace may expose processes whose session leader is outside it (session 0).
fn session_id(pid: i32) -> Option<i32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(") ")?.1.split_whitespace().nth(3)?.parse().ok()
}
impl RunTree {
    fn terminate(&mut self) {
        let Some(root) = self.handle.take() else {
            return;
        };
        // Pin each owned process before signalling; never address a process group or a reused PID.
        let mut handles = vec![(self.pid, root)];
        // A login shell can exit while a background child still holds the output pipe.
        // Its private session survives until the last member exits. Pin and verify each member.
        if let Ok(entries) = std::fs::read_dir("/proc") {
            for entry in entries.flatten() {
                let Some(number) = entry
                    .file_name()
                    .to_str()
                    .and_then(|n| n.parse::<i32>().ok())
                else {
                    continue;
                };
                if number as u32 == self.pid {
                    continue;
                }
                let Some(pid) = rustix::process::Pid::from_raw(number) else {
                    continue;
                };
                if session_id(number)
                    != Some(self.pid as i32)
                {
                    continue;
                }
                if let Ok(fd) =
                    rustix::process::pidfd_open(pid, rustix::process::PidfdFlags::empty())
                {
                    if session_id(number)
                        == Some(self.pid as i32)
                    {
                        handles.push((number as u32, fd));
                    }
                }
            }
        }
        let mut index = 0;
        while index < handles.len() {
            let (pid, fd) = &handles[index];
            let pid = *pid;
            if rustix::process::pidfd_send_signal(fd, rustix::process::Signal::STOP).is_ok() {
                let children = std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children"))
                    .unwrap_or_default();
                for number in children
                    .split_whitespace()
                    .filter_map(|p| p.parse::<i32>().ok())
                {
                    let Some(child) = rustix::process::Pid::from_raw(number) else {
                        continue;
                    };
                    let Ok(handle) =
                        rustix::process::pidfd_open(child, rustix::process::PidfdFlags::empty())
                    else {
                        continue;
                    };
                    let parent = std::fs::read_to_string(format!("/proc/{number}/status"))
                        .ok()
                        .and_then(|s| {
                            s.lines().find_map(|l| {
                                l.strip_prefix("PPid:")
                                    .and_then(|v| v.trim().parse::<u32>().ok())
                            })
                        });
                    if parent == Some(pid) && !handles.iter().any(|(p, _)| *p == number as u32) {
                        handles.push((number as u32, handle));
                    }
                }
            }
            index += 1;
        }
        for (_, fd) in handles.iter().rev() {
            let _ = rustix::process::pidfd_send_signal(fd, rustix::process::Signal::TERM);
            let _ = rustix::process::pidfd_send_signal(fd, rustix::process::Signal::CONT);
        }
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            for (_, fd) in handles.into_iter().rev() {
                let _ = rustix::process::pidfd_send_signal(&fd, rustix::process::Signal::KILL);
            }
        });
    }
}
impl Drop for RunTree {
    fn drop(&mut self) {
        self.terminate();
    }
}
struct Capture {
    first: Vec<u16>,
    last: std::collections::VecDeque<u16>,
    dropped: usize,
}
impl Capture {
    fn push(&mut self, text: &str) {
        for u in text.encode_utf16() {
            if self.first.len() < 16384 {
                self.first.push(u);
            } else {
                if self.last.len() == 16384 {
                    self.last.pop_front();
                    self.dropped += 1;
                }
                self.last.push_back(u);
            }
        }
    }
    fn finish(self) -> String {
        let mut out = String::from_utf16_lossy(&self.first);
        if self.dropped > 0 {
            out.push_str(&format!("\n... [truncated {} bytes] ...\n", self.dropped));
        }
        out.push_str(&String::from_utf16_lossy(
            &self.last.into_iter().collect::<Vec<_>>(),
        ));
        regex::Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]")
            .unwrap()
            .replace_all(&out, "")
            .into_owned()
    }
}
pub(crate) async fn run(
    State(s): State<Server>,
    Path(project): Path<String>,
    body: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> Reply {
    let v = body.map(|b| b.0).unwrap_or_default();
    let command = v["command"].as_str().unwrap_or("").trim();
    if command.is_empty() {
        return Err(bad("Nothing to run"));
    }
    if command.encode_utf16().count() > 16000 {
        return Err(bad("Too long to run (over 16000 characters)"));
    }
    let cwd = api::db(s.clone(), move |db| api::project_path(db, &project)).await?;
    let cmd=tokio::process::Command::new(std::env::var_os("SHELL").unwrap_or("/bin/sh".into()));
    let output=run_command(&s,&cwd,cmd,"-lc",command,Duration::from_secs(120)).await?;
    Ok(api::ok(output))
}

pub(crate) async fn run_command(s:&Server,cwd:&str,mut cmd:tokio::process::Command,option:&str,command:&str,timeout:Duration)->Result<Value,api::Failure>{
    let start = Instant::now();
    // A single pipe preserves the order in which the shell writes stdout and stderr.
    let (read, write) = std::io::pipe().map_err(|e| bad(e.to_string()))?;
    cmd.args([option, command])
        .current_dir(cwd)
        .env_remove("PPM_AI_CHAT")
        .env("TERM", "dumb")
        .env("NO_COLOR", "1")
        .env("PPM_HOME", s.home.join("cli"))
        .env("PPM_RS_HOME", s.home.as_path())
        .stdin(Stdio::null())
        .stdout(write.try_clone().map_err(|e| bad(e.to_string()))?)
        .stderr(write);
    // Isolate the shell from other terminal sessions without signalling a process group.
    unsafe {
        cmd.pre_exec(|| rustix::process::setsid().map(|_| ()).map_err(Into::into));
    }
    let child = cmd.spawn();
    drop(cmd);
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            return Ok(
                json!({"output":e.to_string(),"exitCode":null,"timedOut":false,"stopped":false,"durationMs":start.elapsed().as_millis()}),
            )
        }
    };
    let pid = child.id().ok_or_else(|| bad("Shell PID unavailable"))?;
    let handle = rustix::process::pidfd_open(
        rustix::process::Pid::from_raw(pid as i32).unwrap(),
        rustix::process::PidfdFlags::empty(),
    )
    .map_err(|e| bad(e.to_string()))?;
    let mut tree = RunTree {
        pid,
        handle: Some(handle),
    };
    let mut capture = Capture {
        first: Vec::new(),
        last: Default::default(),
        dropped: 0,
    };
    let mut pipe = tokio::fs::File::from_std(std::fs::File::from(OwnedFd::from(read)));
    let result = tokio::time::timeout(timeout, async {
        let mut buf = [0; 8192];
        let mut pending = Vec::new();
        while let Ok(n) = pipe.read(&mut buf).await {
            if n == 0 {
                break;
            }
            pending.extend_from_slice(&buf[..n]);
            let end = match std::str::from_utf8(&pending) {
                Err(e) if e.error_len().is_none() => e.valid_up_to(),
                _ => pending.len(),
            };
            capture.push(&String::from_utf8_lossy(&pending[..end]));
            pending.drain(..end);
        }
        capture.push(&String::from_utf8_lossy(&pending));
        child.wait().await
    })
    .await;
    let timeout = result.is_err();
    if timeout {
        tree.terminate();
        let _ = child.wait().await;
    } else {
        tree.handle.take();
    }
    Ok(
        json!({"output":capture.finish(),"exitCode":result.ok().and_then(Result::ok).and_then(|s|s.code()),"timedOut":timeout,"stopped":false,"durationMs":start.elapsed().as_millis()}),
    )
}
