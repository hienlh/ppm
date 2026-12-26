//! The environment a chat's Claude CLI gets on the SDK host: TS `buildQueryEnv` (`claude-agent-sdk.ts:541-620`) over
//! `claudeChildBaseEnv` (`:303-328`), complete, because the host is started with a cleared environment and passes
//! `options.env` to the CLI untouched (docs/design/sdk-host.md §5, "Env").

use crate::Server;
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;

/// What decides the environment beside the server's own.
pub(crate) struct EnvInputs<'a> {
    pub(crate) server: &'a Server,
    pub(crate) project: &'a str,
    /// An isolated Assistant session (`opts.assistantSession`).
    pub(crate) assistant: bool,
    /// The chat's account token, if it has one.
    pub(crate) token: Option<&'a str>,
    /// `ai`, for `providers.claude` and the tool switches.
    pub(crate) ai: &'a Value,
    /// Rust's per-account config folder (`CliLogin::config_dir`).
    pub(crate) config_dir: Option<&'a Path>,
    /// The session the CLI runs, for its systemd slice (`chatSessionCliEnv`).
    pub(crate) session_id: Option<&'a str>,
    /// The chat's token for the `ppm` its shells run; none for a CLI that is no chat's (a one-shot, an MCP probe).
    pub(crate) chat_token: Option<&'a crate::chat_cli_token::ChatCliToken>,
}

/// `buildQueryEnv(projectPath, account, { assistantSession })`, then `chatSessionCliEnv` as the TS spawn wrapper does.
pub(crate) fn query_env(i: EnvInputs<'_>) -> HashMap<String, String> {
    let shell: HashMap<String, String> = std::env::vars().collect();
    let mut extra = i.server.chat_child_env(i.project);
    extra.extend(i.chat_token.map(|t| t.env()));
    let artifact_off = !i.server.minimal_mode && crate::tab_tools::tool_on(i.ai, "open_preview");
    let mut env = build(&shell, &extra, i.assistant, i.token, &i.ai["providers"]["claude"], artifact_off);
    if let Some(dir) = i.config_dir {
        env.insert("CLAUDE_CONFIG_DIR".into(), dir.to_string_lossy().into_owned());
    }
    // A night's chat gets no way to reach a remote (`overnight::hook::NIGHT_ENV`).
    for (k, v) in i.session_id.map(|id| crate::overnight::hook::chat_env(i.server, id)).unwrap_or_default() {
        env.insert(k.into(), v);
    }
    crate::chat_session_processes::cli_env_map(env, i.session_id)
}

/// The pure part of `buildQueryEnv`: `shell` is the server's environment, `extra` the PPM entries of
/// `claudeChildBaseEnv` (`AI_CHAT_MARK`, `ppmInstanceEnv`, and for the Assistant `assistantShellEnv`).
fn build(
    shell: &HashMap<String, String>,
    extra: &[(&'static str, String)],
    assistant: bool,
    token: Option<&str>,
    provider: &Value,
    artifact_off: bool,
) -> HashMap<String, String> {
    let mut env = shell.clone();
    env.insert("CLAUDE_CODE_ENTRYPOINT".into(), "ppm".into());
    // A chat resumed on another account goes on (`claude::ACCOUNT_SWITCH_ENV`), as on the argv path.
    let (switch_key, switch_on) = crate::claude::ACCOUNT_SWITCH_ENV;
    env.insert(switch_key.into(), switch_on.into());
    // A server started from a chat's shell has that chat's token in its own environment: never handed on, only the
    // token of the chat this CLI runs (in `extra`).
    env.remove(crate::chat_cli_token::ENV);
    for (k, v) in extra {
        env.insert((*k).into(), v.clone());
    }
    env.remove("EMBEDDED_SEARCH_TOOLS");
    if assistant {
        env.remove("RIPGREP_CONFIG_PATH");
    }

    let shell_var = |k: &str| shell.get(k).cloned().unwrap_or_default();
    // `providerConfig.api_key?.trim() || ""`: JavaScript's trim.
    let settings_key = provider["api_key"].as_str().map(crate::basic::appearance::js_trim).unwrap_or_default().to_owned();
    // `if (account)`: an account with an empty token is still an account, as in TS.
    let (mut api_key, mut oauth) = if !settings_key.is_empty() {
        (settings_key.clone(), String::new())
    } else if let Some(token) = token {
        let oat = token.starts_with("sk-ant-oat");
        (if oat { String::new() } else { token.to_owned() }, if oat { token.to_owned() } else { String::new() })
    } else {
        (shell_var("ANTHROPIC_API_KEY"), shell_var("CLAUDE_CODE_OAUTH_TOKEN"))
    };
    let shell_base = shell_var("ANTHROPIC_BASE_URL");
    let self_proxy = shell_base.contains("/proxy");
    if self_proxy {
        plog!(Warn, "sdk", "[WARN] ", "Ignoring self-referencing ANTHROPIC_BASE_URL from shell: {shell_base}");
    }
    let settings_base = provider["base_url"].as_str().unwrap_or("");
    let base_url = if !settings_base.is_empty() {
        settings_base.to_owned()
    } else if self_proxy {
        String::new()
    } else {
        shell_base
    };
    if self_proxy && settings_key.is_empty() && token.is_none() && shell.get("ANTHROPIC_API_KEY").is_some_and(|v| !v.is_empty()) {
        api_key.clear();
        oauth.clear();
        plog!(Warn, "sdk", "[WARN] ", "Clearing shell ANTHROPIC_API_KEY (paired with self-referencing proxy)");
    }
    env.insert("ANTHROPIC_API_KEY".into(), api_key);
    env.insert("CLAUDE_CODE_OAUTH_TOKEN".into(), oauth);
    env.insert("ANTHROPIC_BASE_URL".into(), base_url);
    env.insert("ANTHROPIC_AUTH_TOKEN".into(), shell_var("ANTHROPIC_AUTH_TOKEN"));
    if truthy(&provider["agent_teams"]) {
        env.insert("CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS".into(), "1".into());
        env.insert("CLAUDE_CODE_ENABLE_TASKS".into(), "1".into());
    }
    if artifact_off {
        env.insert("CLAUDE_CODE_DISABLE_ARTIFACT".into(), "1".into());
    }
    env
}

/// JavaScript truthiness of a config value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn shell(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect()
    }

    fn auth(env: &HashMap<String, String>) -> [&str; 4] {
        ["ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN"].map(|k| env.get(k).map(String::as_str).expect(k))
    }

    #[test]
    fn all_four_auth_keys_are_always_set_and_a_poisoned_key_with_no_account_is_the_shell_s() {
        // TS takes the shell's key when no setting or account names one; a project's `.env` never reaches here,
        // because the env is built from the server's own (the host loads no dotenv, tested in host_life.rs).
        let env = build(&shell(&[("PATH", "/bin")]), &[], false, None, &json!({}), false);
        assert_eq!(auth(&env), ["", "", "", ""]);
        assert_eq!(env["CLAUDE_CODE_ENTRYPOINT"], "ppm");
        assert_eq!(env["CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG"], "1");
        let env = build(&shell(&[("ANTHROPIC_API_KEY", "shell-key")]), &[], false, None, &json!({}), false);
        assert_eq!(auth(&env), ["shell-key", "", "", ""]);
    }

    #[test]
    fn settings_key_beats_the_account_which_beats_the_shell() {
        let sh = shell(&[("ANTHROPIC_API_KEY", "shell-key"), ("CLAUDE_CODE_OAUTH_TOKEN", "shell-oat")]);
        let env = build(&sh, &[], false, Some("sk-ant-oat01-acct"), &json!({"api_key": "  set-key \u{feff}"}), false);
        assert_eq!(auth(&env), ["set-key", "", "", ""]);
        let env = build(&sh, &[], false, Some("sk-ant-oat01-acct"), &json!({"api_key": "   "}), false);
        assert_eq!(auth(&env), ["", "sk-ant-oat01-acct", "", ""]);
        let env = build(&sh, &[], false, Some("sk-ant-api03-acct"), &json!({}), false);
        assert_eq!(auth(&env), ["sk-ant-api03-acct", "", "", ""]);
        let env = build(&sh, &[], false, None, &json!({}), false);
        assert_eq!(auth(&env), ["shell-key", "shell-oat", "", ""]);
    }

    #[test]
    fn a_self_proxy_url_is_dropped_with_its_paired_key_and_settings_base_url_wins() {
        let sh = shell(&[("ANTHROPIC_BASE_URL", "http://127.0.0.1:8080/proxy"), ("ANTHROPIC_API_KEY", "proxy-token"), ("ANTHROPIC_AUTH_TOKEN", "t")]);
        let env = build(&sh, &[], false, None, &json!({}), false);
        assert_eq!(auth(&env), ["", "", "", "t"]);
        let env = build(&sh, &[], false, Some("sk-ant-oat01-a"), &json!({"base_url": "https://gw.test"}), false);
        assert_eq!(auth(&env), ["", "sk-ant-oat01-a", "https://gw.test", "t"]);
        let env = build(&shell(&[("ANTHROPIC_BASE_URL", "https://other.test")]), &[], false, None, &json!({}), false);
        assert_eq!(env["ANTHROPIC_BASE_URL"], "https://other.test");
    }

    #[test]
    fn the_servers_own_chat_token_is_never_handed_on_and_the_chats_is() {
        let sh = shell(&[("PPM_CHAT_TOKEN", "stale"), ("KEEP", "1")]);
        let env = build(&sh, &[], false, None, &json!({}), false);
        assert!(!env.contains_key("PPM_CHAT_TOKEN"));
        assert_eq!(env["KEEP"], "1");
        let env = build(&sh, &[("PPM_CHAT_TOKEN", "fresh".to_owned())], false, None, &json!({}), false);
        assert_eq!(env["PPM_CHAT_TOKEN"], "fresh");
    }

    #[test]
    fn base_env_drops_search_switches_and_adds_ppm_s_entries() {
        let sh = shell(&[("EMBEDDED_SEARCH_TOOLS", "1"), ("RIPGREP_CONFIG_PATH", "/rg"), ("KEEP", "1")]);
        let extra = [("PPM_AI_CHAT", "1".to_owned())];
        let env = build(&sh, &extra, false, None, &json!({"agent_teams": true}), true);
        assert!(!env.contains_key("EMBEDDED_SEARCH_TOOLS"));
        assert_eq!(env["RIPGREP_CONFIG_PATH"], "/rg");
        assert_eq!((env["KEEP"].as_str(), env["PPM_AI_CHAT"].as_str()), ("1", "1"));
        assert_eq!((env["CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS"].as_str(), env["CLAUDE_CODE_ENABLE_TASKS"].as_str()), ("1", "1"));
        assert_eq!(env["CLAUDE_CODE_DISABLE_ARTIFACT"], "1");
        let env = build(&sh, &extra, true, None, &json!({}), false);
        assert!(!env.contains_key("RIPGREP_CONFIG_PATH"));
        assert!(!env.contains_key("CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS") && !env.contains_key("CLAUDE_CODE_DISABLE_ARTIFACT"));
    }
}
