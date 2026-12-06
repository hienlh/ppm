use super::*;
use regex::Regex;
use rusqlite::OptionalExtension;
use std::ffi::OsStr;
use std::sync::LazyLock;

const COMMIT_MESSAGE_TIMEOUT_MS: u64 = 120_000;
/// TS `COMMIT_MESSAGE_MODEL` (`git-commit-message.service.ts`): Claude's alias, not `LOGS_AI_MODEL`.
const COMMIT_MESSAGE_MODEL: &str = "haiku";

/// TS `completeOnce` input for Claude: no `noThinking`; the account is picked beside it (`claude_one_shot_pick`).
fn claude_request(system: &str, prompt: &str) -> Value {
    json!({"model":COMMIT_MESSAGE_MODEL,"timeoutMs":COMMIT_MESSAGE_TIMEOUT_MS,"system":system,"prompt":prompt})
}

pub(crate) fn redact(raw: &str) -> String {
    static RULES: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
        [
        (r"(?i)\b[a-z0-9]+(?:-[a-z0-9]+)+\.trycloudflare\.com\b","<tunnel>.trycloudflare.com"),
        (r"\b(?:sk-[\w-]{20,}|gh[pousr]_[A-Za-z0-9]{30,}|github_pat_\w{30,}|eyJ[\w-]{8,}\.eyJ[\w-]{8,}\.[\w-]*)","[REDACTED]"),
        (r"(\d{6,}:)[\w-]{30,}","${1}[REDACTED]"),
        (r"(://[^/\s:@]*:)[^@\s/]+@","${1}[REDACTED]@"),
        (r#"(?i)([?&#][\w.-]*(?:token|key|secret|passw|auth|code|state|ticket|sig|credential)[\w.-]*=)[^&#\s"'< >\[\]]+"#,"${1}[REDACTED]"),
        (r#"(?i)(\b(?:proxy-)?authorization["']?\s*[:=]\s*["']?)(?:(?:basic|bearer|digest|token)\s+)?[^\s"',;]+"#,"${1}[REDACTED]"),
        (r#"(?i)(\b(?:set-)?cookie["']?\s*[:=]\s*["']?)[^\s=;"']+=[^\r\n"']*"#,"${1}[REDACTED]"),
        (r#"(?i)(\bbearer\s+)[^\s"',;\[\]]+"#,"${1}[REDACTED]"),
        (r#"(?i)((?:token|secret|passw(?:or)?d|api[_-]?key|access[_-]?key|private[_-]?key)["']?\s*[:=]\s*["']?)[^\s"'&,;)}\[\]]+"#,"${1}[REDACTED]"),
    ].into_iter().map(|(pattern,replacement)|(Regex::new(pattern).unwrap(),replacement)).collect()
    });
    RULES.iter().fold(raw.to_owned(), |s, (re, sub)| {
        re.replace_all(&s, *sub).into_owned()
    })
}

/// Picks the Codex model from AI settings, ignoring Claude model IDs (matches TS `git-commit-message.service.ts:62-64`).
fn pick_codex_model(ai: &Value) -> &str {
    ai["providers"]["codex"]["model"]
        .as_str()
        .map(str::trim)
        .filter(|m| !m.is_empty() && !m.to_ascii_lowercase().starts_with("claude"))
        .unwrap_or("")
}

fn clean_commit_message(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("```")
        .and_then(|s| s.split_once('\n'))
        .and_then(|(_, s)| s.strip_suffix("```"))
        .unwrap_or(trimmed);
    stripped.trim().to_owned()
}

pub(super) async fn generate(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
) -> Reply {
    let claude_cli = std::env::var_os("PPM_RS_CLAUDE_CLI").unwrap_or_else(|| "claude".into());
    let codex_cli = crate::codex::cli::cli().unwrap_or_default();
    generate_with_clis(s, name, q, &claude_cli, &codex_cli).await
}

async fn generate_with_clis(
    s: Server,
    name: String,
    q: Params,
    claude_cli: &OsStr,
    codex_cli: &OsStr,
) -> Reply {
    let repo = repo(s.clone(), name, &q).await?;
    let diff = redact(&git(&repo, &["diff", "--cached"]).await?);
    let stat = redact(&git(&repo, &["diff", "--cached", "--stat"]).await?);
    let files = redact(&git(&repo, &["diff", "--cached", "--name-status"]).await?);
    if [diff.as_str(), stat.as_str(), files.as_str()]
        .iter()
        .all(|s| s.trim().is_empty())
    {
        return Err(Failure(StatusCode::CONFLICT, "Nothing is staged".into()));
    }
    let ai: Value = api::db(s.clone(), |db| {
        let raw: Option<String> = db
            .query_row("SELECT value FROM settings WHERE key='ai'", [], |row| row.get(0))
            .optional()?;
        Ok(raw
            .as_deref()
            .and_then(|v| serde_json::from_str::<Value>(v).ok())
            .unwrap_or_else(|| json!({})))
    })
    .await?;
    let provider = ai["default_provider"]
        .as_str()
        .filter(|p| !p.is_empty())
        .unwrap_or("claude");
    if provider != "claude" && provider != "codex" {
        return Err(Failure(
            StatusCode::CONFLICT,
            format!("{provider} cannot draft a commit message. Make Claude or Codex the default provider in Settings."),
        ));
    }
    let diff = if diff.len() > 61440 {
        format!(
            "{}\n... (staged diff truncated at 60 KB)",
            String::from_utf8_lossy(&diff.as_bytes()[..61440])
        )
    } else {
        diff
    };
    let files_trimmed = files.trim();
    let stat_trimmed = stat.trim();
    let prompt = format!(
        "Write a git commit message for these staged changes.\n\nStaged files:\n{}\n\nDiff stat:\n{}\n\nStaged diff:\n{}",
        if files_trimmed.is_empty() { stat_trimmed } else { files_trimmed },
        stat_trimmed,
        diff
    );
    let system = "You write concise, accurate git commit messages from a staged diff. Follow conventional commit style when appropriate (e.g. feat:, fix:, refactor:, docs:, test:, chore:). Keep the subject line under 72 characters. Add a short body after a blank line only when the diff needs explanation. Reply with the commit message only — no markdown code fences, no quotes, and no surrounding commentary.";
    let cwd = s.home.join("one-shot");
    std::fs::create_dir_all(&cwd)
        .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let text = if provider == "codex" {
        let model = pick_codex_model(&ai);
        let codex_home = crate::accounts::codex_one_shot_home(s.clone())
            .await
            .map_err(|e| Failure(StatusCode::BAD_GATEWAY, e))?
            .map(|(_, home)| home);
        let request = json!({
            "model": model,
            "timeoutMs": COMMIT_MESSAGE_TIMEOUT_MS,
            "system": system,
            "prompt": prompt,
        });
        let answer = crate::codex::extension_completion_with_cli(
            codex_cli,
            &cwd,
            codex_home.as_deref().map(std::path::Path::new),
            &request,
        )
        .await
        .map_err(|e| Failure(StatusCode::BAD_GATEWAY, e.to_string()))?;
        answer["text"].as_str().unwrap_or("").to_owned()
    } else {
        // TS `resolveOneShot`: `pickOneShotAccount("claude")`, never the router's pick; a refusal is a 502.
        let account = crate::accounts::claude_one_shot_pick(s.clone(), None)
            .await
            .map_err(|e| Failure(StatusCode::BAD_GATEWAY, e.message))?;
        crate::claude::complete_once(
            &s,
            std::path::Path::new(claude_cli),
            &cwd,
            account,
            &claude_request(system, &prompt),
        )
        .await
        .map_err(|e| Failure(StatusCode::BAD_GATEWAY, e.to_string()))?
    };

    let message = clean_commit_message(&text);
    if message.is_empty() {
        return Err(Failure(
            StatusCode::BAD_GATEWAY,
            "The AI returned an empty commit message".into(),
        ));
    }
    Ok(api::ok(json!({"message": message})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_model_pick_and_fence_stripping_match_ts() {
        assert_eq!(pick_codex_model(&json!({})), "");
        assert_eq!(
            pick_codex_model(&json!({"providers":{"codex":{"model":"gpt-6.2-astra"}}})),
            "gpt-6.2-astra"
        );
        assert_eq!(
            pick_codex_model(&json!({"providers":{"codex":{"model":"Claude-Opus-4"}}})),
            ""
        );
        assert_eq!(
            clean_commit_message("```text\nfeat(git): support codex drafts\n```"),
            "feat(git): support codex drafts"
        );
        assert_eq!(clean_commit_message("  \n  fix: trim me  \n"), "fix: trim me");
        assert_eq!(clean_commit_message("```\n\n```"), "");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn codex_default_provider_drafts_commit_message_via_fake_app_server() {
        use std::os::unix::fs::PermissionsExt;
        use std::process::Command;

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&repo_dir).unwrap();

        let run_git = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(&repo_dir)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        run_git(&["init", "-q", "-b", "main"]);
        run_git(&["config", "user.name", "Tester"]);
        run_git(&["config", "user.email", "tester@example.invalid"]);
        std::fs::write(repo_dir.join("a.txt"), "initial\n").unwrap();
        run_git(&["add", "a.txt"]);
        run_git(&["commit", "-qm", "base"]);

        let server = crate::test_server(&home);
        {
            let db = server._db_anchor.lock().unwrap();
            db.execute(
                "INSERT INTO projects(name,path,sort_order) VALUES('demo',?,0)",
                [repo_dir.to_str().unwrap()],
            )
            .unwrap();
            db.execute(
                "INSERT OR REPLACE INTO settings(key,value) VALUES('ai',?)",
                [json!({
                    "default_provider": "codex",
                    "providers": { "codex": { "model": "gpt-test-codex" } }
                })
                .to_string()],
            )
            .unwrap();
        }

        // Write a fake Codex app-server script that logs received RPC calls and replies with a fenced commit message.
        let rpc_log = dir.path().join("rpc.jsonl");
        let fake_codex = dir.path().join("fake-codex.py");
        let script = format!(
            r#"#!/usr/bin/env python3
import json, sys, os
log_path = {log_path:?}
mode = os.environ.get("FAKE_CODEX_MODE", "ok")
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(msg) + "\n")
    mid = msg.get("id")
    method = msg.get("method")
    if method == "initialize":
        print(json.dumps({{"id": mid, "result": {{"ok": True}}}}), flush=True)
    elif method == "config/read":
        print(json.dumps({{"id": mid, "result": {{"config": {{"mcp_servers": {{"user_srv": {{}}}}}}}}}}), flush=True)
    elif method == "thread/start":
        print(json.dumps({{"id": mid, "result": {{"thread": {{"id": "thr-1"}}}}}}), flush=True)
    elif method == "turn/start":
        print(json.dumps({{"id": mid, "result": {{"turn": {{"id": "turn-1"}}}}}}), flush=True)
        print(json.dumps({{"method": "thread/tokenUsage/updated", "params": {{"threadId": "thr-1", "tokenUsage": {{"total": {{"inputTokens": 12, "outputTokens": 7}}}}}}}}), flush=True)
        if mode == "empty":
            print(json.dumps({{"method": "item/completed", "params": {{"threadId": "thr-1", "item": {{"type": "agentMessage", "text": "   "}}}}}}), flush=True)
            print(json.dumps({{"method": "turn/completed", "params": {{"threadId": "thr-1", "turn": {{"status": "completed"}}}}}}), flush=True)
        elif mode == "fail":
            print(json.dumps({{"method": "turn/completed", "params": {{"threadId": "thr-1", "turn": {{"status": "failed", "error": {{"message": "quota exceeded"}}}}}}}}), flush=True)
        else:
            print(json.dumps({{"method": "item/completed", "params": {{"threadId": "thr-1", "item": {{"type": "agentMessage", "text": "```text\nfeat(auth): redact staged api keys\n```"}}}}}}), flush=True)
            print(json.dumps({{"method": "turn/completed", "params": {{"threadId": "thr-1", "turn": {{"status": "completed"}}}}}}), flush=True)
"#,
            log_path = rpc_log.to_str().unwrap(),
        );
        std::fs::write(&fake_codex, script).unwrap();
        let mut perms = std::fs::metadata(&fake_codex).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_codex, perms).unwrap();

        let query = || {
            let mut m = Params::new();
            m.insert("repo".into(), repo_dir.to_string_lossy().into_owned());
            m
        };

        // 1. Nothing staged -> 409 Conflict.
        let err = generate_with_clis(
            server.clone(),
            "demo".into(),
            query(),
            OsStr::new("/nonexistent-claude"),
            fake_codex.as_os_str(),
        )
        .await
        .unwrap_err();
        assert_eq!(err.0, StatusCode::CONFLICT);
        assert_eq!(err.1, "Nothing is staged");

        // Stage a change containing a secret marker.
        std::fs::write(repo_dir.join("a.txt"), "api_key=fixture-secret-marker\n").unwrap();
        run_git(&["add", "a.txt"]);
        let head_before = run_git(&["rev-parse", "HEAD"]);

        // 2. Codex default provider drafts message, disables user MCP servers, redacts secrets, and leaves HEAD untouched.
        let reply = generate_with_clis(
            server.clone(),
            "demo".into(),
            query(),
            OsStr::new("/nonexistent-claude"),
            fake_codex.as_os_str(),
        )
        .await
        .unwrap();
        assert_eq!(reply.0["data"]["message"], "feat(auth): redact staged api keys");
        assert_eq!(run_git(&["rev-parse", "HEAD"]), head_before);

        let frames: Vec<Value> = std::fs::read_to_string(&rpc_log)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let thread_start = frames.iter().find(|f| f["method"] == "thread/start").unwrap();
        assert_eq!(thread_start["params"]["model"], "gpt-test-codex");
        assert_eq!(thread_start["params"]["sandbox"], "read-only");
        assert_eq!(thread_start["params"]["approvalPolicy"], "never");
        assert_eq!(thread_start["params"]["ephemeral"], true);
        assert_eq!(
            thread_start["params"]["config"]["mcp_servers.user_srv.enabled"],
            false
        );
        let turn_start = frames.iter().find(|f| f["method"] == "turn/start").unwrap();
        let prompt_sent = turn_start["params"]["input"][0]["text"].as_str().unwrap();
        assert!(prompt_sent.contains("[REDACTED]"), "expected redacted diff: {prompt_sent}");
        assert!(!prompt_sent.contains("fixture-secret-marker"), "secret leaked: {prompt_sent}");

        // 3. Claude model name set under codex settings is omitted so Codex uses its own default.
        std::fs::remove_file(&rpc_log).unwrap();
        {
            let db = server._db_anchor.lock().unwrap();
            db.execute(
                "INSERT OR REPLACE INTO settings(key,value) VALUES('ai',?)",
                [json!({
                    "default_provider": "codex",
                    "providers": { "codex": { "model": "claude-opus-5-5" } }
                })
                .to_string()],
            )
            .unwrap();
        }
        let reply2 = generate_with_clis(
            server.clone(),
            "demo".into(),
            query(),
            OsStr::new("/nonexistent-claude"),
            fake_codex.as_os_str(),
        )
        .await
        .unwrap();
        assert_eq!(reply2.0["data"]["message"], "feat(auth): redact staged api keys");
        let frames2: Vec<Value> = std::fs::read_to_string(&rpc_log)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let ts2 = frames2.iter().find(|f| f["method"] == "thread/start").unwrap();
        assert!(ts2["params"].get("model").is_none(), "Claude model must be omitted: {ts2}");

        // 4. Unsupported default provider -> 409 Conflict.
        {
            let db = server._db_anchor.lock().unwrap();
            db.execute(
                "INSERT OR REPLACE INTO settings(key,value) VALUES('ai',?)",
                [json!({"default_provider": "antigravity"}).to_string()],
            )
            .unwrap();
        }
        let unsupported = generate_with_clis(
            server.clone(),
            "demo".into(),
            query(),
            OsStr::new("/nonexistent-claude"),
            fake_codex.as_os_str(),
        )
        .await
        .unwrap_err();
        assert_eq!(unsupported.0, StatusCode::CONFLICT);
        assert!(unsupported.1.contains("cannot draft a commit message"));

        // 5. Missing/unexecutable Codex CLI -> 502 Bad Gateway.
        {
            let db = server._db_anchor.lock().unwrap();
            db.execute(
                "INSERT OR REPLACE INTO settings(key,value) VALUES('ai',?)",
                [json!({"default_provider": "codex"}).to_string()],
            )
            .unwrap();
        }
        let bad_cli = generate_with_clis(
            server,
            "demo".into(),
            query(),
            OsStr::new("/nonexistent-claude"),
            OsStr::new("/nonexistent-codex-binary"),
        )
        .await
        .unwrap_err();
        assert_eq!(bad_cli.0, StatusCode::BAD_GATEWAY);
    }

    /// TS `resolveOneShot` + `generate`: Claude's `haiku` alias, no `noThinking`, on the account `pickOneShotAccount` picks.
    #[cfg(unix)]
    #[tokio::test]
    async fn claude_default_provider_drafts_commit_message_as_ts() {
        use crate::claude::one_shot_fake::FakeCli;
        use std::process::Command;

        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        let run_git = |args: &[&str]| {
            let out = Command::new("git").arg("-C").arg(&repo_dir).args(args).output().unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        run_git(&["init", "-q", "-b", "main"]);
        run_git(&["config", "user.name", "Tester"]);
        run_git(&["config", "user.email", "tester@example.invalid"]);
        std::fs::write(repo_dir.join("a.txt"), "staged\n").unwrap();
        run_git(&["add", "a.txt"]);

        let server = crate::test_server(dir.path().join("home"));
        // The router's round-robin would take a1 first; TS `pickOneShotAccount` takes the least used, a2.
        crate::accounts::seed_claude_account(&server, "a1", "sk-ant-oat-test-a1");
        crate::accounts::seed_claude_account(&server, "a2", "sk-ant-oat-test-token-p26");
        crate::accounts::seed_claude_usage(&server, "a1", 0.5, 0.1);
        crate::accounts::seed_claude_usage(&server, "a2", 0.1, 0.1);
        {
            let db = server._db_anchor.lock().unwrap();
            db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?,0)", [repo_dir.to_str().unwrap()]).unwrap();
        }
        let cli = FakeCli::new(dir.path());
        let mut query = Params::new();
        query.insert("repo".into(), repo_dir.to_string_lossy().into_owned());
        let reply = generate_with_clis(server.clone(), "demo".into(), query, cli.path.as_os_str(), OsStr::new("/nonexistent-codex"))
            .await
            .unwrap();
        assert_eq!(reply.0["data"]["message"], "feat: fake answer");
        assert_eq!(cli.flag("--model").as_deref(), Some("haiku"));
        assert!(!cli.argv().iter().any(|a| a.starts_with("--thinking")), "{:?}", cli.argv());
        assert_eq!(cli.oauth_token().as_deref(), Some("sk-ant-oat-test-token-p26"));
        assert_eq!(crate::accounts::round_robin_cursor(&server), None, "the chats' cursor must not move");
    }
}
