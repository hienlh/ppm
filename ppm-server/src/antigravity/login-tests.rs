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
