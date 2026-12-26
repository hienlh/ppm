//! How a provider process is handed PPM's narrow MCP tokens without leaving them where a chat's shell can read them.
//!
//! - Claude reads its servers from `--mcp-config` files. A file is written only for the moment a CLI starts: into a
//!   folder of its own under `<PPM dir>/claude-cli-mcp/` just before the spawn, and removed as soon as the CLI has
//!   answered `initialize` (it reads its `--mcp-config` files before it answers), or when the start failed. A CLI
//!   started again for a retry gets the file written again at the same path. The token itself is not put in the CLI's
//!   environment: every shell the CLI starts inherits that, and could call PPM's MCP servers directly with it.
//! - Codex is given the token as a header of the thread's server config (`codex_http_headers`), which travels over the
//!   app-server's own pipe: nothing goes into the app-server's environment, which its shells inherit.
//!
//! The SDK host keeps its own folder (`claude-mcp-config/`, which it sweeps when it starts), so the two never meet.

use serde_json::{json, Value};
use std::io;
use std::path::Path;
use std::sync::Arc;

/// The folder under the PPM directory that holds the per-process folders.
pub(crate) const DIR: &str = "claude-cli-mcp";

struct Inner {
    /// Removed with everything in it when the last holder lets go.
    dir: tempfile::TempDir,
    path: String,
    config: Value,
}

/// One Claude `--mcp-config` file: its path (fixed for its life) and what it holds. Cheap to clone; the folder goes when
/// the last clone is dropped.
#[derive(Clone)]
pub(crate) struct McpConfigFile(Arc<Inner>);

impl McpConfigFile {
    /// A file for `config` in a new private folder of `home`. Nothing is written yet (`ConfigFiles::for_start`).
    pub(crate) fn new(home: &Path, config: Value) -> io::Result<Self> {
        let parent = home.join(DIR);
        std::fs::create_dir_all(&parent)?;
        // Created owner-only on unix (`tempfile` makes the folder 0700).
        let dir = tempfile::Builder::new().prefix("cli-").tempdir_in(&parent)?;
        let path = dir.path().join("mcp.json").into_os_string().into_string().map_err(|_| io::Error::other("The PPM directory's path is not UTF-8"))?;
        Ok(Self(Arc::new(Inner { dir, path, config })))
    }

    /// The path the CLI is given; the file is there only while a CLI starts.
    pub(crate) fn path(&self) -> &str {
        &self.0.path
    }

    /// What the file holds (`{"mcpServers": …}`), for the SDK host's options, which take the servers themselves.
    pub(crate) fn config(&self) -> &Value {
        &self.0.config
    }

    fn write(&self) -> io::Result<()> {
        use std::io::Write;
        let mut open = std::fs::OpenOptions::new();
        open.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
        let mut file = open.open(&self.0.path)?;
        file.write_all(&serde_json::to_vec(&self.0.config)?)?;
        file.flush()
    }

    fn remove(&self) {
        if let Err(e) = std::fs::remove_file(&self.0.path) {
            if e.kind() != io::ErrorKind::NotFound {
                log_warn!("mcp", "could not remove an MCP config file in {}: {e}", self.0.dir.path().display());
            }
        }
    }
}

/// The `--mcp-config` files one CLI is started with.
#[derive(Clone, Default)]
pub(crate) struct ConfigFiles(Vec<McpConfigFile>);

impl ConfigFiles {
    pub(crate) fn of<'a>(files: impl IntoIterator<Item = &'a McpConfigFile>) -> Self {
        Self(files.into_iter().cloned().collect())
    }

    /// Writes every file for a CLI about to start. The files stay until the returned guard is dropped: drop it once the
    /// CLI has answered `initialize`, and an error on the way (the spawn, the handshake) drops it too.
    pub(crate) fn for_start(&self) -> io::Result<BeingRead> {
        let reading = BeingRead(self.clone());
        for file in &self.0 {
            file.write()?;
        }
        Ok(reading)
    }
}

/// The files of a CLI that is starting; dropped, they are removed.
pub(crate) struct BeingRead(ConfigFiles);

impl Drop for BeingRead {
    fn drop(&mut self) {
        for file in &self.0 .0 {
            file.remove();
        }
    }
}

/// A Codex thread's `http_headers` for one of PPM's servers: the token over the app-server's pipe, never in its
/// environment (`bearer_token_env_var` would put it there, and every shell of the thread would inherit it).
pub(crate) fn codex_http_headers(token: &str) -> Value {
    json!({"Authorization": format!("Bearer {token}")})
}

#[cfg(test)]
#[path = "mcp_handoff_tests.rs"]
mod tests;

#[cfg(all(test, unix))]
#[path = "mcp_handoff_turn_tests.rs"]
mod turn_tests;
