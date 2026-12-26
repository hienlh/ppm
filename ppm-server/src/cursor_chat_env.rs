//! The environment of a `cursor-agent` process PPM starts for a chat, interactive or scheduled.
//!
//! Like Claude, Codex and Antigravity, the process carries the AI-chat mark and the chat's own narrow token
//! (`PPM_CHAT_TOKEN`, see `chat_cli_token`), so the `ppm` its shells run speaks as the chat and never reaches for the
//! user's token. Whatever the server itself inherited (a spec token, a chat token of the chat that started it) is
//! dropped first.

use crate::chat_cli_token::{self, ChatCliToken};

/// Sets `cmd`'s chat environment: the AI-chat mark, `env` (the server's per-chat entries), and the chat's token when
/// there is one. With no token (a schedule that targets a folder, not a project) the shell's `ppm` finds the mark alone
/// and refuses to run rather than read the user's token (`cli::ai_chat_shell::credential_for`).
pub(crate) fn configure(
    cmd: &mut tokio::process::Command,
    env: &[(&'static str, String)],
    chat_token: Option<&ChatCliToken>,
) {
    cmd.env("PPM_AI_CHAT", "1")
        .env_remove("PPM_SPEC_URL")
        .env_remove("PPM_SPEC_TOKEN")
        // A chat token the server inherited is never handed on.
        .env_remove(chat_cli_token::ENV);
    for (k, v) in env {
        cmd.env(k, v);
    }
    if let Some(token) = chat_token {
        let (k, v) = token.env();
        cmd.env(k, v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    fn env_of(cmd: &tokio::process::Command, key: &str) -> Option<Option<String>> {
        cmd.as_std()
            .get_envs()
            .find(|(k, _)| *k == OsStr::new(key))
            .map(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
    }

    #[test]
    fn cursor_chat_process_carries_its_chat_token_and_the_mark() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let held = server.chat_cli_tokens.open("cursor-chat", "demo");
        let mut cmd = tokio::process::Command::new("cursor-agent");
        configure(&mut cmd, &server.chat_child_env("demo"), Some(&held));

        assert_eq!(env_of(&cmd, chat_cli_token::ENV), Some(Some(held.token().to_owned())));
        assert_eq!(env_of(&cmd, "PPM_AI_CHAT"), Some(Some("1".to_owned())));
        // Spec access is configured after this, by `configure_cursor_child`; what the server inherited is dropped.
        assert_eq!(env_of(&cmd, "PPM_SPEC_TOKEN"), Some(None));
        assert_eq!(env_of(&cmd, "PPM_SPEC_URL"), Some(None));
        assert!(server.chat_cli_tokens.resolve(held.token()).is_some(), "the token is live while the process holds it");
    }

    #[test]
    fn cursor_chat_process_without_a_project_gets_the_mark_but_no_token() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let mut cmd = tokio::process::Command::new("cursor-agent");
        configure(&mut cmd, &server.instance_env(), None);
        // The token is removed, never inherited; the mark stays, so the shell's `ppm` refuses instead of falling back.
        assert_eq!(env_of(&cmd, chat_cli_token::ENV), Some(None));
        assert_eq!(env_of(&cmd, "PPM_AI_CHAT"), Some(Some("1".to_owned())));
    }
}
