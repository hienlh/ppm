use super::*;

#[test]
fn oauth_token_gate_accepts_current_and_legacy_files_but_not_directories() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!has_oauth_token(dir.path()));
    for relative in [
        ".gemini/antigravity-cli/antigravity-oauth-token",
        ".gemini/jetski-standalone-oauth-token",
    ] {
        let token = dir.path().join(relative);
        std::fs::create_dir_all(&token).unwrap();
        assert!(!has_oauth_token(dir.path()));
        std::fs::remove_dir(&token).unwrap();
        std::fs::write(&token, "synthetic-test-token").unwrap();
        assert!(has_oauth_token(dir.path()));
        std::fs::remove_file(token).unwrap();
    }
}

#[test]
fn a_login_that_saved_no_token_names_the_files_agy_wrote_and_never_their_contents() {
    let dir = tempfile::tempdir().unwrap();
    assert!(home_file_names(dir.path()).is_empty());
    assert!(no_token_message(&[]).contains("agy wrote no files"));

    let cli = dir.path().join(".gemini/antigravity-cli");
    std::fs::create_dir_all(&cli).unwrap();
    std::fs::write(cli.join("antigravity-oauth-token-unified"), "SECRET-VALUE-123").unwrap();
    std::fs::write(dir.path().join(".gemini/projects.json"), "{}").unwrap();
    // Outside `.gemini` is not listed.
    std::fs::write(dir.path().join("elsewhere.txt"), "x").unwrap();

    let names = home_file_names(dir.path());
    assert_eq!(
        names,
        vec![".gemini/antigravity-cli/antigravity-oauth-token-unified", ".gemini/projects.json"]
    );
    let message = no_token_message(&names);
    assert!(message.contains("antigravity-oauth-token-unified"), "{message}");
    assert!(!message.contains("SECRET-VALUE-123"));
    // A name nobody knows yet is not a token, so the gate still says "none".
    assert!(!has_oauth_token(dir.path()));
}

#[test]
fn the_list_of_written_files_is_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let gemini = dir.path().join(".gemini");
    std::fs::create_dir_all(&gemini).unwrap();
    for i in 0..100 {
        std::fs::write(gemini.join(format!("f{i:03}")), "").unwrap();
    }
    assert_eq!(home_file_names(dir.path()).len(), 40);
    assert!(no_token_message(&home_file_names(dir.path())).len() <= 240);
}

// The Windows environment contract is also exercised by connection's platform
// matrix test; this subprocess test runs on Unix build hosts without Google auth.
#[cfg(unix)]
#[tokio::test]
async fn login_saves_isolated_current_token_and_keeps_it_for_quota_processes() {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::test_server(dir.path());
    let home = dir.path().join("antigravity-accounts/test-account");
    let bin = home.join(".local/bin/agy");
    std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
    crate::test_fake_script::write_fake_script(&bin, r#"#!/bin/sh
set -eu
test "${AGY_CLI_FORCE_FILE_TOKEN_STORAGE:-}" = 1
if [ "$1" = acp ] && [ "$2" = --login ]; then
  echo 'https://accounts.google.com/o/oauth2/auth?test=ppm311'
  read -r code
  test "$code" = synthetic-test-code
  mkdir -p "$HOME/.gemini/antigravity-cli"
  printf '%s' synthetic-test-token > "$HOME/.gemini/antigravity-cli/antigravity-oauth-token"
else
  test -f "$HOME/.gemini/antigravity-cli/antigravity-oauth-token"
  printf '%s' '{"models":[]}'
fi
"#);
    let account_home = home.to_string_lossy().into_owned();
    api::db(s.clone(), move |db| {
        accounts(db)?;
        db.execute(
            "INSERT INTO antigravity_accounts(id,label,home,status) VALUES ('test-account','Test',?1,'active')",
            [account_home],
        )?;
        Ok(())
    }).await.unwrap();
    let started = start_inner(s.clone(), json!({"accountId":"test-account"})).await.unwrap().0;
    let id = started["data"]["id"].as_str().unwrap();
    let pending = flow(&s, id).unwrap();
    let (tx, rx) = oneshot::channel();
    pending.submit.send(("synthetic-test-code".into(), tx)).await.unwrap();
    let result = tokio::time::timeout(Duration::from_secs(10), rx).await.unwrap().unwrap();
    assert_eq!(result["state"], "done", "{result}");
    assert!(has_oauth_token(&home));
    assert!(!home.join(".gemini/jetski-standalone-oauth-token").exists());
    assert!(!dir.path().join(".gemini").exists());
    // Same command builder is used by the quota/refresh path.
    let output = agy_command(Some(&home), true).unwrap()
        .args(["-p", "/usage", "--output-format", "json"])
        .output().await.unwrap();
    assert!(output.status.success());
    FLOWS.lock().unwrap().remove(&(s.home.to_path_buf(), id.to_owned()));
}
