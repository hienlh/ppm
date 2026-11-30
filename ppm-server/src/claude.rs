use crate::accounts::CliLogin;
use serde_json::{json, Value};
use std::{io, path::Path, process::Stdio};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
};

/// Newline-delimited JSON on the pinned Claude CLI's stdio transport.
pub struct Connection {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    partial_frame: Vec<u8>,
}

impl Connection {
    pub fn spawn(cli: &Path, cwd: &Path, login: &CliLogin, args: &[&str]) -> io::Result<Self> {
        let mut command = Command::new(cli);
        if let Some(dir) = &login.config_dir {
            command.env("CLAUDE_CONFIG_DIR", dir);
        }
        let mut child = command
            .args([
                "-p",
                "--verbose",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--permission-prompt-tool",
                "stdio",
            ])
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let input = child.stdin.take().expect("piped stdin");
        let output = BufReader::new(child.stdout.take().expect("piped stdout"));
        Ok(Self {
            child,
            input,
            output,
            partial_frame: Vec::new(),
        })
    }

    pub async fn send(&mut self, frame: &Value) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(frame)?;
        bytes.push(b'\n');
        self.input.write_all(&bytes).await?;
        self.input.flush().await
    }

    pub async fn receive(&mut self) -> io::Result<Value> {
        let bytes = &mut self.partial_frame;
        loop {
            let chunk = self.output.fill_buf().await?;
            if chunk.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Claude closed its output",
                ));
            }
            let newline = chunk.iter().position(|b| *b == b'\n');
            let count = newline.unwrap_or(chunk.len());
            if bytes.len() + count > 50 * 1024 * 1024 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Claude frame exceeded 50 MiB",
                ));
            }
            bytes.extend_from_slice(&chunk[..count]);
            self.output.consume(count + usize::from(newline.is_some()));
            if newline.is_some() {
                let result = serde_json::from_slice(bytes);
                bytes.clear();
                return Ok(result?);
            }
        }
    }

    pub async fn initialize(&mut self) -> io::Result<Value> {
        self.initialize_with(json!({"subtype":"initialize"})).await
    }

    pub async fn initialize_with(&mut self, request:Value) -> io::Result<Value> {
        let id = uuid::Uuid::new_v4().to_string();
        self.send(
            &json!({"type":"control_request","request_id":id,"request":request}),
        )
        .await?;
        let frame = self.receive().await?;
        let response = &frame["response"];
        if frame["type"] != "control_response"
            || response["request_id"] != id
            || response["subtype"] != "success"
        {
            return Err(io::Error::other(
                "Claude rejected the initialization handshake",
            ));
        }
        Ok(response["response"].clone())
    }

    pub async fn cancel(mut self) -> io::Result<()> {
        if let Some(pid)=self.child.id().and_then(|n|rustix::process::Pid::from_raw(n as i32)) {
            rustix::process::kill_process(pid,rustix::process::Signal::TERM)?;
        }
        if tokio::time::timeout(std::time::Duration::from_secs(3),self.child.wait()).await.is_err(){
            self.child.kill().await?;
        }
        Ok(())
    }

    pub async fn finish(mut self) -> io::Result<()> {
        drop(self.input);
        if self.child.wait().await?.success() {
            Ok(())
        } else {
            Err(io::Error::other("Claude exited unsuccessfully"))
        }
    }
}

pub async fn check(cli: &Path, cwd: &Path) -> io::Result<()> {
    let login = CliLogin {
        config_dir: std::env::var_os("CLAUDE_CONFIG_DIR").map(Into::into),
    };
    let mut connection = Connection::spawn(cli, cwd, &login, &[])?;
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        connection.initialize().await?;
        connection.finish().await
    })
    .await??;
    Ok(())
}

pub async fn complete_once(
    cli: &Path,
    cwd: &Path,
    login: &CliLogin,
    system: &str,
    prompt: &str,
) -> io::Result<String> {
    tokio::time::timeout(std::time::Duration::from_secs(120), async {
        let mut conn = Connection::spawn(cli, cwd, login, &["--model","haiku","--tools","","--strict-mcp-config","--setting-sources","","--no-session-persistence","--max-turns","1","--system-prompt",system])?;
        conn.initialize().await?;
        conn.send(&json!({"type":"user","session_id":"","parent_tool_use_id":null,"message":{"role":"user","content":prompt}})).await?;
        loop {
            let frame = conn.receive().await?;
            match frame["type"].as_str() {
                Some("control_request") => {
                    conn.send(&json!({"type":"control_response","response":{"request_id":frame["request_id"],"subtype":"error","error":"Tools are disabled for this request"}})).await?;
                }
                Some("result") => {
                    if frame["subtype"] != "success" || frame["is_error"] == true {
                        return Err(io::Error::other("Claude did not complete the request"));
                    }
                    let result = frame["result"].as_str().filter(|s| !s.trim().is_empty()).ok_or_else(||io::Error::other("The AI returned an empty commit message"))?.trim().to_owned();
                    conn.finish().await?;
                    return Ok(result);
                }
                _ => {}
            }
        }
    }).await?
}
