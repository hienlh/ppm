use crate::api;
pub(crate) mod cli;
pub(crate) mod managed;
use serde_json::{json, Value};

/// Translate a validated PPM mode into the policy for a Codex thread (`permissionModeToCodex`).
/// Smart and Ask are `untrusted`: every command outside codex's trusted read-only set comes to PPM,
/// which runs it, asks the judge or shows a card (`on-request` would let the model run anything inside
/// the sandbox unasked, hard limits included). `limits_in_bypass`: the user's "Always-ask limits also
/// in Bypass" switch, which brings Bypass's commands to PPM for the limits.
pub(crate) fn permission(
    mode: Option<&Value>,
    configured: Option<&str>,
    assistant: bool,
    limits_in_bypass: bool,
) -> Result<Value, api::Failure> {
    let raw = match mode {
        None => configured.unwrap_or("bypassPermissions"),
        Some(value) => value
            .as_str()
            .ok_or_else(|| api::bad("Invalid permission mode"))?,
    };
    let (sandbox, approval) = match raw {
        "default" => ("read-only", "untrusted"),
        "acceptEdits" => ("workspace-write", "untrusted"),
        "plan" => ("read-only", "never"),
        "bypassPermissions" => ("danger-full-access", if limits_in_bypass { "untrusted" } else { "never" }),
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
    io::{AsyncBufReadExt, BufReader},
    process::{Child, ChildStdout, Command},
};
use crate::provider_input::ProviderInput;

pub(crate) struct Client {
    child: Child,
    #[cfg(windows)]
    tree: crate::win_proc_tree::CliProcessTree,
    input: ProviderInput,
    output: BufReader<ChildStdout>,
    partial: Vec<u8>,
    next: u64,
}
impl Client {
    pub async fn open(cwd: &Path) -> io::Result<Self> {
        Self::open_with_tools(cwd, None, None, None,None,None).await
    }

    pub async fn open_with_tools(cwd: &Path, access: Option<&crate::specs::mcp::Access>, db:Option<&crate::database::mcp::Access>,design:Option<&crate::design_mcp::Access>,assistant:Option<&crate::assistant::mcp::Access>,tabs:Option<&crate::tab_tools::Access>) -> io::Result<Self> {
        Self::open_scoped(cwd,None,access,db,design,assistant,tabs).await
    }
    pub(crate) async fn open_scoped(cwd:&Path,home:Option<&Path>,access:Option<&crate::specs::mcp::Access>,db:Option<&crate::database::mcp::Access>,design:Option<&crate::design_mcp::Access>,assistant:Option<&crate::assistant::mcp::Access>,tabs:Option<&crate::tab_tools::Access>) -> io::Result<Self> {
        Self::open_scoped_with_env(cwd, home, access, db, design, assistant, tabs, &[]).await
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn open_scoped_with_env(cwd:&Path,home:Option<&Path>,access:Option<&crate::specs::mcp::Access>,db:Option<&crate::database::mcp::Access>,design:Option<&crate::design_mcp::Access>,assistant:Option<&crate::assistant::mcp::Access>,tabs:Option<&crate::tab_tools::Access>,extra_env:&[(&str,String)]) -> io::Result<Self> {
        let cli = cli::cli()?;
        Self::open_with_cli_env(&cli, cwd, home, access, db, design, assistant, tabs, extra_env).await
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn open_with_cli(cli:&std::ffi::OsStr,cwd:&Path,home:Option<&Path>,access:Option<&crate::specs::mcp::Access>,db:Option<&crate::database::mcp::Access>,design:Option<&crate::design_mcp::Access>,assistant:Option<&crate::assistant::mcp::Access>,tabs:Option<&crate::tab_tools::Access>) -> io::Result<Self> {
        Self::open_with_cli_env(cli, cwd, home, access, db, design, assistant, tabs, &[]).await
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn open_with_cli_env(cli:&std::ffi::OsStr,cwd:&Path,home:Option<&Path>,access:Option<&crate::specs::mcp::Access>,db:Option<&crate::database::mcp::Access>,design:Option<&crate::design_mcp::Access>,assistant:Option<&crate::assistant::mcp::Access>,tabs:Option<&crate::tab_tools::Access>,extra_env:&[(&str,String)]) -> io::Result<Self> {
        // An empty name is what a caller holds when `cli::cli()` found no CLI it may run: refused, never looked up again
        // from the project's directory.
        if cli.is_empty() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "Codex CLI not found on this server (PATH or PPM_RS_CODEX_CLI)"));
        }
        let mut cmd = Command::new(cli);
        cmd.env_remove(crate::tab_tools::CODEX_TOKEN_ENV);
        if let Some(tabs)=tabs{tabs.configure_child(&mut cmd);}
        cmd.env_remove("PPM_DESIGN_MCP_TOKEN");
        if let Some(design)=design{design.configure_child(&mut cmd);}
        cmd.env_remove("PPM_DB_TOOLS_MCP_TOKEN");
        if let Some(db)=db { db.configure_child(&mut cmd); }
        cmd.env_remove("PPM_SESSIONS_MCP_TOKEN");
        cmd.env_remove("PPM_SPECS_MCP_TOKEN");
        cmd.env_remove("PPM_ASSISTANT_MCP_TOKEN");
        if let Some(access)=assistant{access.configure(&mut cmd);}
        if let Some(access) = access {
            access.configure_child(&mut cmd);
        }
        // Managed account environments belong to the running TS host. The default login is the CLI's.
        if std::env::var_os("CODEX_HOME")
            .is_some_and(|p| Path::new(&p).components().any(|c| c.as_os_str() == ".ppm"))
        {
            cmd.env_remove("CODEX_HOME");
        }
        if let Some(home)=home {cmd.env("CODEX_HOME",home);}
        // A chat token in the server's own environment (a server started from a chat's shell) is never handed on; a
        // chat's app-server is given its own in `extra_env`.
        cmd.env_remove(crate::chat_cli_token::ENV);
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut child = cmd
            .arg("app-server")
            .current_dir(cwd)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        #[cfg(windows)]
        let tree = crate::win_proc_tree::CliProcessTree::attach(child.id());
        let input = ProviderInput::new(child.stdin.take().unwrap());
        let output = BufReader::new(child.stdout.take().unwrap());
        let mut rpc = Self {
            child,
            #[cfg(windows)]
            tree,
            input,
            output,
            partial: vec![],
            next: 0,
        };
        rpc.request("initialize",json!({"clientInfo":{"name":"ppm_rs","version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":true}})).await?;
        rpc.send(&json!({"method":"initialized"})).await?;
        Ok(rpc)
    }
    /// The frame is written once it is flushed too: on Windows `write_all` returns as soon as the write is queued.
    pub async fn send(&mut self, frame: &Value) -> io::Result<()> {
        self.input.send(frame).await
    }
    /// `send` as an owned future: a task that runs it finishes the write and the flush whoever started it.
    pub(crate) fn send_owned(&self, frame: &Value) -> impl std::future::Future<Output = io::Result<()>> + Send + 'static {
        self.input.send_owned(frame)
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
                return Err(io::Error::other("Codex frame exceeded 50 MiB: Codex sent more data at once than PPM can read. Updating the Codex CLI may fix this."));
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
        #[cfg(windows)]
        let leftovers = self.tree.snapshot_leftovers();
        self.input.close().await;
        if tokio::time::timeout(std::time::Duration::from_secs(2), self.child.wait())
            .await
            .is_err()
        {
            #[cfg(windows)]
            {
                self.tree.terminate();
                let _ = self.child.kill().await;
                let _ = tokio::time::timeout(std::time::Duration::from_secs(2), self.child.wait())
                    .await;
            }
            #[cfg(not(windows))]
            {
                let _ = self.child.kill().await;
            }
        } else {
            #[cfg(windows)]
            self.tree.finish_and_reap("codex", leftovers);
        }
    }
}

pub(crate) async fn extension_completion_with_cli(
    cli: &std::ffi::OsStr,
    cwd: &Path,
    home: Option<&Path>,
    input: &Value,
) -> io::Result<Value> {
    let timeout = input["timeoutMs"].as_u64().ok_or_else(||io::Error::other("Missing timeout"))?;
    let model = input["model"].as_str().map(str::trim).filter(|m| !m.is_empty());
    tokio::time::timeout(std::time::Duration::from_millis(timeout), async {
        let mut rpc = Client::open_with_cli(cli, cwd, home, None, None, None, None, None).await?;
        let config = rpc.request("config/read",json!({"cwd":cwd,"includeLayers":false})).await?;
        let config = config["config"].as_object().ok_or_else(||io::Error::other("Codex did not return its configuration"))?;
        let mut overrides = json!({"features.shell_tool":false,"features.multi_agent":false,
            "features.image_generation":false,"features.apps":false,"features.plugins":false,
            "web_search":if input["webSearch"]==true {"live"} else {"disabled"}});
        if let Some(servers) = config.get("mcp_servers").filter(|v|!v.is_null()) {
            for name in servers.as_object().ok_or_else(||io::Error::other("Invalid MCP configuration"))?.keys() {
                if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c,b'-'|b'_')) {
                    return Err(io::Error::other("Cannot disable configured MCP server"));
                }
                overrides[format!("mcp_servers.{name}.enabled")] = json!(false);
            }
        }
        let mut thread_params = json!({"cwd":cwd,"sandbox":"read-only",
            "approvalPolicy":"never","ephemeral":true,"developerInstructions":input["system"],"config":overrides});
        if let Some(m) = model {
            thread_params["model"] = json!(m);
        }
        let thread = rpc.request("thread/start", thread_params).await?;
        let id = thread["thread"]["id"].as_str().ok_or_else(||io::Error::other("Codex started no thread"))?;
        let mut params = json!({"threadId":id,"input":[{"type":"text","text":input["prompt"],"text_elements":[]}]});
        if let Some(m) = model {
            params["model"] = json!(m);
        }
        if let Some(schema) = input.get("jsonSchema") { params["outputSchema"] = schema.clone(); }
        rpc.request("turn/start",params).await?;
        let mut delta = String::new();
        let mut message = None;
        let mut tokens = Value::Null;
        loop {
            let frame = rpc.read().await?;
            let p = &frame["params"];
            if frame.get("id").is_some() {
                rpc.send(&json!({"id":frame["id"],"error":{"code":-32601,"message":"Unavailable in a one-shot completion"}})).await?;
                continue;
            }
            if p["threadId"] != id { continue; }
            match frame["method"].as_str() {
                Some("item/agentMessage/delta") => delta.push_str(p["delta"].as_str().unwrap_or("")),
                Some("item/completed") if p["item"]["type"]=="agentMessage" => message=p["item"]["text"].as_str().map(str::to_owned),
                Some("thread/tokenUsage/updated") => tokens=p["tokenUsage"]["total"].clone(),
                Some("turn/completed") => {
                    let status = p["turn"]["status"].as_str().unwrap_or("");
                    if status != "completed" {
                        let reason = p["turn"]["error"]["message"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .unwrap_or_else(|| format!("turn {status}"));
                        return Err(io::Error::other(format!("Codex did not answer: {reason}")));
                    }
                    break;
                }
                _ => {}
            }
        }
        rpc.close().await;
        Ok(json!({"text":message.unwrap_or(delta),"provider":"codex","model":model.unwrap_or(""),
            "inputTokens":tokens["inputTokens"].as_u64().unwrap_or(0),"outputTokens":tokens["outputTokens"].as_u64().unwrap_or(0)}))
    }).await.map_err(|_| io::Error::other("Codex took too long to answer"))?
}

#[cfg(test)]
mod permission_tests {
    use super::*;

    fn policy(mode: &str, assistant: bool, limits: bool) -> Value {
        permission(Some(&json!(mode)), None, assistant, limits).unwrap()
    }

    #[test]
    fn smart_and_ask_bring_every_untrusted_command_to_ppm() {
        assert_eq!(policy("default", false, false), json!({"sandbox":"read-only","approvalPolicy":"untrusted"}));
        assert_eq!(policy("acceptEdits", false, false), json!({"sandbox":"workspace-write","approvalPolicy":"untrusted"}));
        assert_eq!(policy("plan", false, true), json!({"sandbox":"read-only","approvalPolicy":"never"}));
        assert_eq!(policy("bypassPermissions", false, false), json!({"sandbox":"danger-full-access","approvalPolicy":"never"}));
        assert_eq!(policy("bypassPermissions", false, true), json!({"sandbox":"danger-full-access","approvalPolicy":"untrusted"}));
        assert_eq!(policy("bypassPermissions", true, true), json!({"sandbox":"read-only","approvalPolicy":"untrusted"}));
        assert_eq!(permission(None, None, false, true).unwrap()["approvalPolicy"], "untrusted", "unset is Bypass");
        assert!(permission(Some(&json!("x")), None, false, false).is_err());
    }
}
