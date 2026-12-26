use super::*;
use serde_json::json;
use std::path::PathBuf;

fn exists(file: &McpConfigFile) -> bool {
    Path::new(file.path()).exists()
}

fn bearer_in_file(file: &McpConfigFile, server: &str) -> String {
    let written: Value = serde_json::from_slice(&std::fs::read(file.path()).unwrap()).unwrap();
    written["mcpServers"][server]["headers"]["Authorization"].as_str().unwrap_or_default().to_owned()
}

/// What the tab tools and the Assistant hand a Claude CLI is on disk only while a CLI starts: not when the access is
/// made, gone once the start is over (while the access, and so the CLI's token, lives on), written again at the same
/// path for a CLI started again, and its folder gone with the access.
#[test]
fn mcp_config_file_removed_after_init() {
    let home = tempfile::tempdir().unwrap();
    let s = crate::test_server(home.path());
    let tabs = crate::tab_tools::Access::new(&s, "chat-1").unwrap();
    let assistant = crate::assistant::mcp::Access::new(&s, "assistant-1").unwrap();
    let files = [(tabs.config_file().unwrap().clone(), "ppm-tabs"), (assistant.config_file().clone(), "ppm-assistant")];
    for (file, _) in &files {
        assert!(Path::new(file.path()).starts_with(s.home.join(DIR)), "{}", file.path());
        assert!(!exists(file), "nothing is written before a CLI starts");
    }
    let both = ConfigFiles::of(files.iter().map(|(f, _)| f));
    let reading = both.for_start().unwrap();
    for (file, server) in &files {
        assert!(bearer_in_file(file, server).starts_with("Bearer "), "{server}");
    }
    let assistant_token = bearer_in_file(&files[1].0, "ppm-assistant")["Bearer ".len()..].to_owned();
    drop(reading);
    for (file, server) in &files {
        assert!(!exists(file), "{server}: removed once the CLI answered");
    }
    assert_eq!(s.assistant_tokens.resolve(&assistant_token).as_deref(), Some("assistant-1"), "the token itself stays live");

    // A CLI started again for a retry: the same path, written again, removed again.
    let again = both.for_start().unwrap();
    assert!(files.iter().all(|(f, _)| exists(f)));
    drop(again);
    assert!(files.iter().all(|(f, _)| !exists(f)));

    let dirs: Vec<PathBuf> = files.iter().map(|(f, _)| Path::new(f.path()).parent().unwrap().to_path_buf()).collect();
    drop((tabs, assistant, files, both));
    assert!(dirs.iter().all(|d| !d.exists()), "each folder goes with the last holder");
}

/// A start that fails (the spawn, or the handshake) still removes the files: the guard is dropped on the way out.
#[tokio::test]
async fn mcp_config_file_removed_on_spawn_failure() {
    let home = tempfile::tempdir().unwrap();
    let s = crate::test_server(home.path());
    let tabs = crate::tab_tools::Access::new(&s, "chat-1").unwrap();
    let assistant = crate::assistant::mcp::Access::new(&s, "assistant-1").unwrap();
    let files = ConfigFiles::of([tabs.config_file().unwrap(), assistant.config_file()]);
    let missing_cli = home.path().join("no-such-claude");
    let start = || -> io::Result<crate::claude::Connection> {
        let _reading = files.for_start()?;
        assert!(exists(tabs.config_file().unwrap()) && exists(assistant.config_file()));
        crate::claude::Connection::spawn(&missing_cli, home.path(), &Default::default(), &["--mcp-config", tabs.path()])
    };
    assert!(start().is_err(), "the CLI is not there");
    assert!(!exists(tabs.config_file().unwrap()) && !exists(assistant.config_file()), "removed although both accesses live on");
}

/// The Assistant's Codex thread is handed its token in the thread's server config (over the app-server's pipe); the
/// app-server's environment, which every shell of the thread inherits, holds no MCP token of PPM's at all, while the
/// chat's own `PPM_CHAT_TOKEN` (which its shells' `ppm` needs) is still given.
#[test]
fn assistant_token_not_in_codex_shell_env() {
    let home = tempfile::tempdir().unwrap();
    let s = crate::test_server(home.path());
    let assistant = crate::assistant::mcp::Access::new(&s, "assistant-1").unwrap();
    let specs = crate::specs::mcp::Access::new_scoped(&s, "demo", "chat-1", true, true).unwrap();
    let tabs = crate::tab_tools::Access::remote(&s, "chat-1");
    let configs = [assistant.config(), specs.thread_config(), specs.sessions_config(), tabs.thread_config()];
    for config in &configs {
        assert!(config.get("bearer_token_env_var").is_none(), "{config}");
        let header = config["http_headers"]["Authorization"].as_str().unwrap_or_default();
        assert!(header.starts_with("Bearer ") && header.len() > "Bearer ".len(), "{config}");
    }
    let token = &configs[0]["http_headers"]["Authorization"].as_str().unwrap()["Bearer ".len()..];
    assert_eq!(s.assistant_tokens.resolve(token).as_deref(), Some("assistant-1"));

    let chat_token = s.chat_cli_tokens.open("assistant-1", "__assistant__");
    let mut extra = s.chat_child_env("__assistant__");
    extra.push(chat_token.env());
    let cmd = crate::codex::app_server_command(std::ffi::OsStr::new("codex"), None, &extra);
    let envs: Vec<(String, Option<String>)> = cmd
        .as_std()
        .get_envs()
        .map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned())))
        .collect();
    for name in crate::codex::MCP_TOKEN_ENVS {
        assert!(envs.iter().any(|(k, v)| k == name && v.is_none()), "{name} is removed, never set: {envs:?}");
    }
    assert!(envs.iter().all(|(_, v)| v.as_deref() != Some(token)), "the Assistant's token is in no variable");
    assert!(envs.iter().any(|(k, v)| k == crate::chat_cli_token::ENV && v.is_some()), "the chat token still goes");
}

#[test]
fn codex_headers_carry_the_bearer() {
    assert_eq!(codex_http_headers("t-1"), json!({"Authorization": "Bearer t-1"}));
}
