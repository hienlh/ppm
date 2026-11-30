use super::*;
use regex::Regex;
use rusqlite::OptionalExtension;
use std::sync::LazyLock;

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

pub(super) async fn generate(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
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
    let provider: String = api::db(s.clone(), |db| {
        Ok(db
            .query_row(
                "SELECT json_extract(value,'$.default_provider') FROM settings WHERE key='ai'",
                [],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
            .unwrap_or_else(|| "claude".into()))
    })
    .await?;
    if provider != "claude" {
        return Err(if provider == "codex" {
            Failure(
                StatusCode::BAD_GATEWAY,
                "Codex is not available right now".into(),
            )
        } else {
            Failure(StatusCode::CONFLICT,format!("{provider} cannot draft a commit message. Make Claude or Codex the default provider in Settings."))
        });
    }
    let diff = if diff.len() > 61440 {
        format!(
            "{}\n... (staged diff truncated at 60 KB)",
            String::from_utf8_lossy(&diff.as_bytes()[..61440])
        )
    } else {
        diff
    };
    let prompt=format!("Write a git commit message for these staged changes.\n\nStaged files:\n{}\n\nDiff stat:\n{}\n\nStaged diff:\n{}",files.trim(),stat.trim(),diff);
    let system="You write concise, accurate git commit messages from a staged diff. Follow conventional commit style when appropriate (e.g. feat:, fix:, refactor:, docs:, test:, chore:). Keep the subject line under 72 characters. Add a short body after a blank line only when the diff needs explanation. Reply with the commit message only — no markdown code fences, no quotes, and no surrounding commentary.";
    let cwd = s.home.join("one-shot");
    std::fs::create_dir_all(&cwd)
        .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let cli = std::env::var_os("PPM_RS_CLAUDE_CLI").unwrap_or_else(|| "claude".into());
    let text = crate::claude::complete_once(
        std::path::Path::new(&cli),
        &cwd,
        &crate::accounts::CliLogin::default(),
        system,
        &prompt,
    )
    .await
    .map_err(|e| Failure(StatusCode::BAD_GATEWAY, e.to_string()))?;
    let message = text
        .strip_prefix("```")
        .and_then(|s| s.split_once('\n'))
        .and_then(|(_, s)| s.strip_suffix("```"))
        .unwrap_or(&text)
        .trim();
    if message.is_empty() {
        return Err(Failure(
            StatusCode::BAD_GATEWAY,
            "The AI returned an empty commit message".into(),
        ));
    }
    Ok(api::ok(json!({"message":message})))
}
