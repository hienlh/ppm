use crate::{
    api::{self, bad, Reply},
    Server,
};
use axum::{
    extract::{Path, State},
    Json,
};
use serde_json::{json, Value};
#[cfg(target_os = "linux")]
use std::os::fd::OwnedFd;
use std::{
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::io::AsyncReadExt;

#[cfg(target_os = "linux")]
struct RunTree {
    pid: u32,
    handle: Option<OwnedFd>,
}
// A namespace may expose processes whose session leader is outside it (session 0).
#[cfg(target_os = "linux")]
fn session_id(pid: i32) -> Option<i32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(") ")?.1.split_whitespace().nth(3)?.parse().ok()
}
#[cfg(target_os = "linux")]
impl RunTree {
    fn open(pid: u32) -> Result<Self, api::Failure> {
        let handle = rustix::process::pidfd_open(
            rustix::process::Pid::from_raw(pid as i32).unwrap(),
            rustix::process::PidfdFlags::empty(),
        )
        .map_err(|e| bad(e.to_string()))?;
        Ok(Self {
            pid,
            handle: Some(handle),
        })
    }
    fn disarm(&mut self) {
        self.handle.take();
    }
    fn mark_reaped(&self) {}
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

#[cfg(target_os = "macos")]
struct RunTree {
    pid: u32,
    start: Option<super::proc_id::ProcStart>,
    active: bool,
}

#[cfg(target_os = "macos")]
impl RunTree {
    fn open(pid: u32) -> Result<Self, api::Failure> {
        let start = i32::try_from(pid)
            .ok()
            .and_then(super::proc_id::macos::start_time);
        Ok(Self {
            pid,
            start,
            active: start.is_some(),
        })
    }
    fn disarm(&mut self) {
        self.active = false;
    }
    fn mark_reaped(&self) {}
    fn terminate(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        let Some(root_start) = self.start else {
            return;
        };
        let snap = super::proc_id::macos::snapshot();
        let members = super::proc_id::collect_tree_members(self.pid, root_start, &snap);
        for &(pid, start) in members.iter().rev() {
            let _ = super::proc_id::macos::signal_if_same(
                pid as i32,
                start,
                rustix::process::Signal::TERM,
            );
        }
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            for (pid, start) in members.into_iter().rev() {
                let _ = super::proc_id::macos::signal_if_same(
                    pid as i32,
                    start,
                    rustix::process::Signal::KILL,
                );
            }
        });
    }
}

#[cfg(all(unix, not(target_os = "linux"), not(target_os = "macos")))]
struct RunTree {
    pid: i32,
    active: bool,
    reaped: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(all(unix, not(target_os = "linux"), not(target_os = "macos")))]
impl RunTree {
    fn open(pid: u32) -> Result<Self, api::Failure> {
        let pid = i32::try_from(pid)
            .ok()
            .filter(|&p| p > 0)
            .ok_or_else(|| bad("Shell PID unavailable"))?;
        Ok(Self {
            pid,
            active: true,
            reaped: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        })
    }
    fn disarm(&mut self) {
        self.active = false;
    }
    fn mark_reaped(&self) {
        self.reaped.store(true, std::sync::atomic::Ordering::Release);
    }
    fn terminate(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        if self.reaped.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        let Some(rpid) = rustix::process::Pid::from_raw(self.pid) else {
            return;
        };
        if rustix::process::kill_process(rpid, rustix::process::Signal::TERM).is_ok() {
            let reaped = self.reaped.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(3)).await;
                if !reaped.load(std::sync::atomic::Ordering::Acquire) {
                    let _ = rustix::process::kill_process(rpid, rustix::process::Signal::KILL);
                }
            });
        }
    }
}

#[cfg(windows)]
struct RunTree {
    process: Option<super::proc_id::win::PinnedProcess>,
    job: Option<super::proc_id::win::JobObject>,
}

#[cfg(windows)]
impl RunTree {
    fn open(pid: u32) -> Result<Self, api::Failure> {
        let process =
            super::proc_id::win::PinnedProcess::open(pid, true).map_err(|e| bad(e.to_string()))?;
        let job = super::proc_id::win::JobObject::create_and_assign(&process);
        Ok(Self {
            process: Some(process),
            job,
        })
    }
    fn disarm(&mut self) {
        self.job.take();
        self.process.take();
    }
    fn mark_reaped(&self) {}
    fn terminate(&mut self) {
        if let Some(job) = self.job.take() {
            job.terminate();
        }
        if let Some(process) = self.process.take() {
            let _ = process.terminate();
        }
    }
}

impl Drop for RunTree {
    fn drop(&mut self) {
        self.terminate();
    }
}
/// How much of a command's output `run_command` keeps.
#[derive(Clone, Copy)]
pub(crate) enum OutputCap {
    /// A chat's Run: the first and last 16384 UTF-16 units, as the TS `BoundedBuffer` keeps.
    ChatRun,
    /// The first and last `n` bytes of UTF-8, cut on character boundaries.
    Bytes(usize),
}
enum Captured {
    Run(Capture),
    Bytes(ByteCapture),
}
impl Captured {
    fn new(cap: OutputCap) -> Self {
        match cap {
            OutputCap::ChatRun => Self::Run(Capture { first: Vec::new(), last: Default::default(), dropped: 0 }),
            OutputCap::Bytes(cap) => Self::Bytes(ByteCapture { first: Vec::new(), last: Default::default(), dropped: 0, cap }),
        }
    }
    fn push(&mut self, text: &str) {
        match self {
            Self::Run(c) => c.push(text),
            Self::Bytes(c) => c.push(text),
        }
    }
    fn finish(self) -> String {
        match self {
            Self::Run(c) => c.finish(),
            Self::Bytes(c) => c.finish(),
        }
    }
}
fn strip_ansi(out: &str) -> String {
    regex::Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]")
        .unwrap()
        .replace_all(out, "")
        .into_owned()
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
        strip_ansi(&out)
    }
}
/// Keeps the first and last `cap` bytes of UTF-8 output; neither end holds a partial character
/// and `dropped` counts every byte left out.
struct ByteCapture {
    first: Vec<u8>,
    last: std::collections::VecDeque<u8>,
    dropped: usize,
    cap: usize,
}
impl ByteCapture {
    fn push(&mut self, mut text: &str) {
        if self.last.is_empty() && self.first.len() < self.cap {
            let mut end = text.len().min(self.cap - self.first.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            let head = &text.as_bytes()[..end];
            let need = self.first.len() + head.len();
            if need > self.first.capacity() {
                let target = (self.first.capacity() * 2).max(need).min(self.cap);
                self.first.reserve_exact(target - self.first.len());
            }
            self.first.extend_from_slice(head);
            text = &text[end..];
        }
        let mut bytes = text.as_bytes();
        // Evict before extending, so the tail's buffer never grows past `cap`.
        if bytes.len() >= self.cap {
            self.dropped += self.last.len() + bytes.len() - self.cap;
            self.last.clear();
            bytes = &bytes[bytes.len() - self.cap..];
        } else {
            let over = (self.last.len() + bytes.len()).saturating_sub(self.cap);
            self.last.drain(..over);
            self.dropped += over;
        }
        let need = self.last.len() + bytes.len();
        if need > self.last.capacity() {
            let target = (self.last.capacity() * 2).max(need).min(self.cap);
            self.last.reserve_exact(target - self.last.len());
        }
        self.last.extend(bytes);
    }
    fn finish(mut self) -> String {
        // The tail may start inside a character: drop its continuation bytes too.
        while self.last.front().is_some_and(|b| b & 0xC0 == 0x80) {
            self.last.pop_front();
            self.dropped += 1;
        }
        let mut out = String::from_utf8(self.first).expect("cut on a char boundary");
        if self.dropped > 0 {
            out.push_str(&format!("\n... [truncated {} bytes] ...\n", self.dropped));
        }
        out.push_str(&String::from_utf8(self.last.into_iter().collect()).expect("starts on a char boundary"));
        strip_ansi(&out)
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
    #[cfg(not(windows))]
    let (cmd, flag) = (
        tokio::process::Command::new(std::env::var_os("SHELL").unwrap_or("/bin/sh".into())),
        "-lc",
    );
    #[cfg(windows)]
    let (cmd, flag) = (
        tokio::process::Command::new(
            std::env::var_os("COMSPEC").unwrap_or_else(|| "cmd.exe".into()),
        ),
        "/C",
    );
    let output = run_command(&s, &cwd, cmd, flag, command, Duration::from_secs(120), OutputCap::ChatRun).await?;
    Ok(api::ok(output))
}

/// Formats a Windows `cmd.exe /d /s /c` raw command-line argument matching TS
/// `src/services/code-block-run.ts` (`["cmd.exe", "/d", "/s", "/c", \`"${command}"\`]` with
/// `windowsVerbatimArguments: true`). Wrapping with outer quotes under `/s /c` makes `cmd.exe`
/// strip only the outer pair and preserve all inner quotes verbatim.
#[cfg(any(windows, test))]
fn windows_cmd_raw_arg(command: &str) -> String {
    format!("\"{command}\"")
}

/// Returns the fixed `cmd.exe` switch prefix plus the verbatim raw argument for Windows `shell/run`.
#[cfg(test)]
fn windows_cmd_invocation(command: &str) -> ([&'static str; 3], String) {
    (["/d", "/s", "/c"], windows_cmd_raw_arg(command))
}

/// A Run's environment beside what it inherits from the server. The Run is the user's: a chat's token and AI mark that a
/// server started from a chat's shell inherited are not handed on (`chat_cli_token::SHELL_MARKS`).
fn run_env(s: &Server, cmd: &mut tokio::process::Command) {
    // See `terminal::spawn`: beside a ppm-rs-only home, `PPM_HOME` keeps a TS `ppm` out of the real `~/.ppm`; in TS's
    // folder `PPM_HOME` alone names it.
    let ppm_home = match crate::storage::home_kind() {
        crate::storage::HomeKind::RsHome => {
            cmd.env("PPM_RS_HOME", s.home.as_path());
            s.home.join("cli")
        }
        crate::storage::HomeKind::TsHome => {
            cmd.env_remove("PPM_RS_HOME");
            s.home.to_path_buf()
        }
    };
    for mark in crate::chat_cli_token::SHELL_MARKS {
        cmd.env_remove(mark);
    }
    cmd.env("TERM", "dumb").env("NO_COLOR", "1").env("PPM_HOME", ppm_home);
    for (k, v) in s.instance_env() {
        cmd.env(k, v);
    }
}

/// `cap`: how much output to keep at each end (`OutputCap::ChatRun` for a chat's Run).
pub(crate) async fn run_command(s:&Server,cwd:&str,mut cmd:tokio::process::Command,option:&str,command:&str,timeout:Duration,cap:OutputCap)->Result<Value,api::Failure>{
    let start = Instant::now();
    // A single pipe preserves the order in which the shell writes stdout and stderr.
    let (read, write) = std::io::pipe().map_err(|e| bad(e.to_string()))?;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if option.eq_ignore_ascii_case("/C") {
            cmd.as_std_mut()
                .args(["/d", "/s", "/c"])
                .raw_arg(windows_cmd_raw_arg(command));
        } else {
            cmd.args([option, command]);
        }
    }
    #[cfg(not(windows))]
    {
        cmd.args([option, command]);
    }
    run_env(s, &mut cmd);
    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(write.try_clone().map_err(|e| bad(e.to_string()))?)
        .stderr(write);
    // Isolate the shell from other terminal sessions without signalling a process group.
    #[cfg(unix)]
    unsafe {
        cmd.pre_exec(|| rustix::process::setsid().map(|_| ()).map_err(Into::into));
    }
    // A console program the server starts for a chat's Run: no console window on Windows.
    crate::hidden_spawn::hide(cmd.as_std_mut());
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
    let mut tree = RunTree::open(pid)?;
    let mut capture = Captured::new(cap);
    #[cfg(unix)]
    let mut pipe = tokio::fs::File::from_std(std::fs::File::from(std::os::fd::OwnedFd::from(read)));
    #[cfg(windows)]
    let mut pipe =
        tokio::fs::File::from_std(std::fs::File::from(std::os::windows::io::OwnedHandle::from(read)));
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
        tree.mark_reaped();
    } else {
        tree.disarm();
    }
    Ok(
        json!({"output":capture.finish(),"exitCode":result.ok().and_then(Result::ok).and_then(|s|s.code()),"timedOut":timeout,"stopped":false,"durationMs":start.elapsed().as_millis()}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Run removes the chat marks outright, so whatever the server's own environment holds, its child has neither.
    #[test]
    fn a_run_does_not_inherit_a_chat_token() {
        let home = tempfile::tempdir().unwrap();
        let s = crate::test_server(home.path());
        let mut cmd = tokio::process::Command::new("sh");
        run_env(&s, &mut cmd);
        let removed: Vec<_> = cmd.as_std().get_envs().filter(|(_, v)| v.is_none()).map(|(k, _)| k.to_owned()).collect();
        for mark in crate::chat_cli_token::SHELL_MARKS {
            assert!(removed.iter().any(|k| k == mark), "{mark} is removed from a Run: {removed:?}");
        }
    }

    fn bytes(cap: usize) -> ByteCapture {
        ByteCapture { first: Vec::new(), last: Default::default(), dropped: 0, cap }
    }

    #[test]
    fn the_judge_capture_never_holds_more_than_its_cap_at_either_end() {
        let cap = 4 * 1024 * 1024;
        let mut c = bytes(cap);
        let chunk = "a".repeat(8192);
        for _ in 0..1025 {
            c.push(&chunk);
        }
        // 512 chunks fill the head, 512 the tail, the 1025th evicts one chunk.
        assert_eq!((c.first.len(), c.last.len(), c.dropped), (cap, cap, 8192));
        assert!(c.first.capacity() <= cap, "head capacity {}", c.first.capacity());
        assert!(c.last.capacity() <= cap, "tail capacity {}", c.last.capacity());
    }

    #[test]
    fn a_chunk_larger_than_the_cap_keeps_only_its_own_last_bytes() {
        let mut c = bytes(16);
        c.push("0123456789abcdef");
        c.push("tail");
        let big = format!("{}LAST-SIXTEEN-BYT", "z".repeat(40));
        c.push(&big);
        assert_eq!(c.last.iter().copied().collect::<Vec<_>>(), b"LAST-SIXTEEN-BYT");
        assert_eq!(c.dropped, 4 + 40);
        assert!(c.last.capacity() <= 16);
        assert_eq!(c.finish(), "0123456789abcdef\n... [truncated 44 bytes] ...\nLAST-SIXTEEN-BYT");
    }

    #[test]
    fn windows_cmd_raw_arg_preserves_quoted_exe_with_spaces_and_args_verbatim() {
        let quoted = r#""C:\path with space\x.exe" "arg""#;
        let (flags, raw) = windows_cmd_invocation(quoted);
        assert_eq!(flags, ["/d", "/s", "/c"]);
        assert_eq!(raw, r#"""C:\path with space\x.exe" "arg"""#);
        // Must NOT backslash-escape inner quotes (cmd.exe /C does not unescape MSVCRT \").
        assert!(!raw.contains(r#"\""#));

        let chained = r#"echo "hello world" & exit /b 3"#;
        assert_eq!(
            windows_cmd_raw_arg(chained),
            r#""echo "hello world" & exit /b 3""#
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_cmd_raw_arg_executes_quoted_path_with_spaces() {
        use std::os::windows::process::CommandExt;
        let dir = tempfile::tempdir().unwrap();
        let spaced = dir.path().join("path with space");
        std::fs::create_dir_all(&spaced).unwrap();
        let script = spaced.join("x.cmd");
        std::fs::write(&script, "@echo off\r\necho GOT:%~1\r\n").unwrap();
        let command = format!("\"{}\" \"arg with space\"", script.display());
        let out = std::process::Command::new("cmd.exe")
            .args(["/d", "/s", "/c"])
            .raw_arg(windows_cmd_raw_arg(&command))
            .output()
            .unwrap();
        assert!(out.status.success(), "stderr={}", String::from_utf8_lossy(&out.stderr));
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("GOT:arg with space"),
            "stdout={}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
}
