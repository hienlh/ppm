use crate::api;
use serde_json::{json, Value};

/// Translate a validated PPM mode into the policy for a Codex thread.
pub(crate) fn permission(
    mode: Option<&Value>,
    configured: Option<&str>,
    design: bool,
    assistant: bool,
) -> Result<Value, api::Failure> {
    let raw = match mode {
        None => configured.unwrap_or("bypassPermissions"),
        Some(value) => value
            .as_str()
            .ok_or_else(|| api::bad("Invalid permission mode"))?,
    };
    let (sandbox, approval) = match raw {
        "default" => ("read-only", "on-request"),
        "acceptEdits" => (
            "workspace-write",
            if design { "untrusted" } else { "on-request" },
        ),
        "plan" => ("read-only", "never"),
        "bypassPermissions" => ("danger-full-access", "never"),
        _ => return Err(api::bad("Invalid permission mode")),
    };
    Ok(if assistant {
        json!({"sandbox":"read-only","approvalPolicy":"untrusted"})
    } else {
        json!({"sandbox":sandbox,"approvalPolicy":approval})
    })
}

use std::{io, path::Path, process::Stdio};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
};

pub(crate) struct Client {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    partial: Vec<u8>,
    next: u64,
}
impl Client {
    pub async fn open(cwd: &Path) -> io::Result<Self> {
        let mut cmd =
            Command::new(std::env::var_os("PPM_RS_CODEX_CLI").unwrap_or_else(|| "codex".into()));
        // Managed account environments belong to the running TS host. The default login is the CLI's.
        if std::env::var_os("CODEX_HOME")
            .is_some_and(|p| Path::new(&p).components().any(|c| c.as_os_str() == ".ppm"))
        {
            cmd.env_remove("CODEX_HOME");
        }
        let mut child = cmd
            .arg("app-server")
            .current_dir(cwd)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let mut rpc = Self {
            child,
            input,
            output,
            partial: vec![],
            next: 0,
        };
        rpc.request("initialize",json!({"clientInfo":{"name":"ppm_rs","version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":true}})).await?;
        rpc.send(&json!({"method":"initialized"})).await?;
        Ok(rpc)
    }
    pub async fn send(&mut self, frame: &Value) -> io::Result<()> {
        let mut data = serde_json::to_vec(frame)?;
        data.push(b'\n');
        self.input.write_all(&data).await
    }
    pub async fn call(&mut self, method: &str, params: Value) -> io::Result<u64> {
        self.next += 1;
        self.send(&json!({"id":self.next,"method":method,"params":params}))
            .await?;
        Ok(self.next)
    }
    pub async fn read(&mut self) -> io::Result<Value> {
        loop {
            let buf = self.output.fill_buf().await?;
            if buf.is_empty() {
                return Err(io::Error::other("Codex app-server closed its output"));
            }
            let end = buf.iter().position(|b| *b == b'\n');
            let n = end.unwrap_or(buf.len());
            if n + self.partial.len() > 50 * 1024 * 1024 {
                return Err(io::Error::other("Codex frame exceeded 50 MiB"));
            }
            self.partial.extend_from_slice(&buf[..n]);
            self.output.consume(n + usize::from(end.is_some()));
            if end.is_some() {
                let result = serde_json::from_slice(&self.partial);
                self.partial.clear();
                return Ok(result?);
            }
        }
    }
    pub async fn request(&mut self, method: &str, params: Value) -> io::Result<Value> {
        let id = self.call(method, params).await?;
        tokio::time::timeout(std::time::Duration::from_secs(30),async{
            loop {
                let frame=self.read().await?;
                if frame.get("method").is_none() && frame["id"]==id {
                    if let Some(e)=frame.get("error"){return Err(io::Error::other(e["message"].as_str().unwrap_or("Codex request failed").to_owned()));}
                    return Ok(frame["result"].clone());
                } else if frame.get("id").is_some() && frame.get("method").is_some(){
                    self.send(&json!({"id":frame["id"],"error":{"code":-32601,"message":"Unsupported during initialization"}})).await?;
                }
            }
        }).await?
    }
    pub async fn close(mut self) {
        drop(self.input);
        if tokio::time::timeout(std::time::Duration::from_secs(2), self.child.wait())
            .await
            .is_err()
        {
            let _ = self.child.kill().await;
        }
    }
}
