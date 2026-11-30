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
}

impl Connection {
    pub fn spawn(cli: &Path, cwd: &Path, login: &CliLogin, args: &[&str]) -> io::Result<Self> {
        let mut child = Command::new(cli)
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
            .env("CLAUDE_CONFIG_DIR", &login.config_dir)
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
        })
    }

    pub async fn send(&mut self, frame: &Value) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(frame)?;
        bytes.push(b'\n');
        self.input.write_all(&bytes).await?;
        self.input.flush().await
    }

    pub async fn receive(&mut self) -> io::Result<Value> {
        let mut bytes = Vec::new();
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
                return Ok(serde_json::from_slice(&bytes)?);
            }
        }
    }

    pub async fn initialize(&mut self) -> io::Result<Value> {
        let id = uuid::Uuid::new_v4().to_string();
        self.send(
            &json!({"type":"control_request","request_id":id,"request":{"subtype":"initialize"}}),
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
    let login = CliLogin::for_claude()?;
    let mut connection = Connection::spawn(cli, cwd, &login, &[])?;
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        connection.initialize().await?;
        connection.finish().await
    })
    .await??;
    Ok(())
}
