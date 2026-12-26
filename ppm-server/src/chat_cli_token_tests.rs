//! The chat token store's life (held, released, renamed, revoked) and the provider processes it is handed to.

use super::*;

const PROJECT: &str = "demo";

#[test]
fn chat_token_released_when_process_access_drops() {
    let tokens = ChatCliTokens::default();
    let first = tokens.open("s1", PROJECT);
    let token = first.token().to_owned();
    assert_eq!(tokens.resolve(&token), Some(Caller::Chat { session: "s1".into(), project: PROJECT.into() }));
    let second = tokens.open("s1", PROJECT);
    assert_eq!(second.token(), token, "a second process of the session carries the same token");
    assert_ne!(tokens.open("s1", "other").token(), token, "another project is another token");
    drop(first);
    assert!(tokens.resolve(&token).is_some(), "the second process still carries it");
    drop(second);
    assert_eq!(tokens.resolve(&token), None, "no process carries it any more");
    assert_eq!(tokens.len(), 0);
    assert_ne!(tokens.open("s1", PROJECT).token(), token, "a new process is given a new token");
    for bad in ["", "nope", &"x".repeat(201)] {
        assert_eq!(tokens.resolve(bad), None);
    }
}

#[test]
fn a_renamed_chat_keeps_its_token_and_a_revoked_one_loses_it() {
    let tokens = ChatCliTokens::default();
    let held = tokens.open("ppm-id", PROJECT);
    held.rekey_session("acp-id", "ppm-id");
    assert_eq!(tokens.resolve(held.token()), Some(Caller::Chat { session: "acp-id".into(), project: PROJECT.into() }));
    tokens.revoke("acp-id");
    assert_eq!(tokens.resolve(held.token()), None);
}

#[test]
fn the_hello_finds_a_live_token_by_its_name_only() {
    let tokens = ChatCliTokens::default();
    let held = tokens.open("s1", PROJECT);
    let id = hello_id(held.token());
    assert_eq!(id.len(), 64);
    assert_ne!(id, held.token(), "the name is not the token");
    assert_eq!(tokens.hello_key(&id).as_deref(), Some(held.token()));
    assert_eq!(tokens.hello_key(&hello_id("another")), None);
    assert_eq!(tokens.hello_key("short"), None);
    tokens.revoke("s1");
    assert_eq!(tokens.hello_key(&id), None, "a deleted chat's token gets no proof");
}

#[test]
fn ai_chat_checks_honour_caller_without_header() {
    let mut headers = HeaderMap::new();
    let mut chat = Extensions::new();
    assert!(!from_ai_chat(&headers, &chat));
    chat.insert(Caller::Chat { session: "s1".into(), project: PROJECT.into() });
    assert!(from_ai_chat(&headers, &chat), "a chat-token request with no header");
    headers.insert(AI_CHAT_HEADER, "1".parse().unwrap());
    assert!(from_ai_chat(&headers, &Extensions::new()), "the header of an older CLI");
    headers.insert(AI_CHAT_HEADER, "0".parse().unwrap());
    assert!(!from_ai_chat(&headers, &Extensions::new()));
}

#[tokio::test]
async fn provider_envs_carry_the_chat_token() {
    let dir = tempfile::tempdir().unwrap();
    let server = crate::test_server(dir.path());
    let held = server.chat_cli_tokens.open("chat-1", PROJECT);
    let claude = crate::chat::claude_spawn::child_env(&server, PROJECT, &held);
    assert!(claude.contains(&(ENV, held.token().to_owned())), "{claude:?}");
    let inputs = |chat_token| crate::chat::claude_env::EnvInputs {
        server: &server, project: PROJECT, assistant: false, token: None, ai: &serde_json::Value::Null, config_dir: None, session_id: None, chat_token,
    };
    assert_eq!(crate::chat::claude_env::query_env(inputs(Some(&held))).get(ENV).map(String::as_str), Some(held.token()));
    assert_eq!(crate::chat::claude_env::query_env(inputs(None)).get(ENV), None, "a CLI that is no chat's gets none");
    // A CLI's fingerprint leaves the per-session token out, as it does the session id: a spare still matches.
    let print = |env: &[(&'static str, String)]| {
        let (none, null) = (None, serde_json::Value::Null);
        crate::chat::claude_spawn::print(&["--model", "m"], &[], crate::chat::claude_spawn::Facts {
            cwd: dir.path(), env, restricted: false, assistant_cfg: &null, binding: &null, design: false, specs: None, config_dir: &none, init: &null,
        })
        .digest(None)
    };
    let (mine, another, profile) = (vec![held.env()], vec![(ENV, "another-token".to_owned())], vec![("PPM_PROFILE", "dev".to_owned())]);
    assert_eq!(print(mine.as_slice()), print(another.as_slice()));
    assert_ne!(print(mine.as_slice()), print(profile.as_slice()));
    // The process itself: a fake Codex app-server and a fake agy write down the token they were started with.
    #[cfg(unix)]
    {
        use std::time::Duration;
        for agy in [false, true] {
            let out = dir.path().join(format!("env-{agy}"));
            let cli = dir.path().join(format!("fake-{agy}"));
            crate::test_fakes::write_fake(&cli, "#!/bin/sh\nprintf '%s' \"$PPM_CHAT_TOKEN\" > \"$PPM_TEST_ENV_OUT\"\n");
            let env = vec![held.env(), ("PPM_TEST_ENV_OUT", out.to_string_lossy().into_owned())];
            if agy {
                let _client = crate::antigravity::acp::AcpClient::spawn_with_env(Some(cli.as_path()), dir.path(), None, false, &[], &env).unwrap();
                for _ in 0..200 {
                    if std::fs::read_to_string(&out).is_ok_and(|t| !t.is_empty()) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            } else {
                // The fake answers nothing, so the open fails once it has run.
                let open = crate::codex::Client::open_with_cli_env(cli.as_os_str(), dir.path(), None, None, None, None, None, None, &env);
                let _ = tokio::time::timeout(Duration::from_secs(20), open).await;
            }
            assert_eq!(std::fs::read_to_string(&out).unwrap_or_default(), held.token(), "agy={agy}");
        }
    }
}
