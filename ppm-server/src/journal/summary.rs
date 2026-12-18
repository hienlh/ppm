use super::*;
use regex::Regex;
use std::{path::Path as FsPath, sync::LazyLock};

pub(super) async fn request(State(server): State<Server>, raw: Bytes) -> Reply {
    let input: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let today = jiff::Zoned::now().date();
    let default = today.to_string();
    let day = input
        .get("day")
        .map_or(Some(default.as_str()), Value::as_str);
    let Some(day) = day.filter(|s| {
        valid(s)
            && *s <= default.as_str()
            && *s
                >= today
                    .checked_sub(jiff::Span::new().days(7))
                    .unwrap()
                    .to_string()
                    .as_str()
    }) else {
        return Ok(invalid("day must be one of the last 7 days, YYYY-MM-DD"));
    };
    Ok(success(run(server, day.to_string()).await?))
}

fn safe(raw: &str) -> String {
    static PATTERN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----|\b(?:sk-[A-Za-z0-9_-]{16,}|gh[po]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|eyJ[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{5,})").unwrap()
    });
    crate::git::message::redact(&PATTERN.replace_all(raw, "[REDACTED]"))
}
fn prompt(header: &str, data: &str) -> String {
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new("(?i)</?data>").unwrap());
    format!(
        "{header}\n<data>\n{}\n</data>",
        TAG.replace_all(data, |cap: &regex::Captures| cap[0].replace('<', "‹"))
    )
}
/// TS `LOGS_AI_MODEL` and `SUMMARY_TIMEOUT_MS` (`journal-startup.ts`).
const SUMMARY_MODEL: &str = "claude-haiku-4-5";
const SUMMARY_TIMEOUT_MS: u64 = 120_000;

/// TS `summarize`: `completeOnce({ prompt, systemPrompt, model: LOGS_AI_MODEL, noThinking: true, timeoutMs })`.
fn summary_request(system: &str, prompt: &str) -> Value {
    json!({"model":SUMMARY_MODEL,"timeoutMs":SUMMARY_TIMEOUT_MS,"noThinking":true,"system":system,"prompt":prompt})
}

async fn write(
    s: &Server,
    key: String,
    name: String,
    day: String,
    system: &str,
    prompt: String,
) -> Result<String, String> {
    let cli = crate::app_files::claude_cli();
    write_with_cli(s, FsPath::new(&cli), key, name, day, system, prompt).await
}

async fn write_with_cli(
    s: &Server,
    cli: &FsPath,
    key: String,
    name: String,
    day: String,
    system: &str,
    prompt: String,
) -> Result<String, String> {
    let cwd = s.home.join("one-shot");
    std::fs::create_dir_all(&cwd).map_err(|e| e.to_string())?;
    // TS `summarize` passes no `accountId`, so `claudeCompleteOnce` takes the router's next account.
    let account = crate::accounts::claude_one_shot_login(s.clone()).await?;
    let answer = crate::claude::complete_once(s, cli, &cwd, account, &summary_request(system, &prompt))
        .await
        .map_err(|e| e.to_string())?;
    let mut lines = answer.trim().lines().peekable();
    while lines.peek().is_some_and(|s| {
        let t = s.trim_start_matches('#');
        (1..=6).contains(&(s.len() - t.len())) && t.starts_with(char::is_whitespace)
    }) {
        lines.next();
    }
    let text = safe(
        &lines
            .map(|s| {
                if s.starts_with("# ") || s.starts_with("## ") {
                    format!("**{}**", s.trim_start_matches('#').trim_start())
                } else {
                    s.into()
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
    );
    let mut summary = text.trim().chars().take(6000).collect::<String>();
    if text.trim().chars().count() > 6000 {
        summary.push('…');
    }
    if summary.is_empty() {
        return Err("the model answered nothing".into());
    }
    let content = summary.clone();
    let events = s.events.clone();
    let result = api::db(s.clone(), move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let old = page(&tx, &key, &name, &day)?;
        let body = sections::summary_section(old["body"].as_str().unwrap(), Some(&content));
        change(tx, &key, &name, &day, old, &body, None, "summary", &events)
    })
    .await
    .map_err(|e| e.1)?;
    if !result.0.is_success() {
        return Err(result.1 .0["error"]
            .as_str()
            .unwrap_or("Journal write failed")
            .into());
    }
    Ok(summary)
}

pub(super) async fn run(server: Server, day: String) -> Result<Value, api::Failure> {
    let _serial = server.journal_runs.lock().await;
    let target = day.clone();
    let projects=api::db(server.clone(),move|db|{
        let at=jiff::Timestamp::now().as_millisecond();
        db.execute("DELETE FROM journal_history WHERE at<?",[at-60*86_400_000])?;
        let mut stmt=db.prepare("SELECT p.path,p.name,coalesce(j.body,'') FROM projects p LEFT JOIN journal_pages j ON p.path=j.project AND j.day=? ORDER BY p.sort_order,p.rowid")?;
        let rows=stmt.query_map([&target],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        rows.into_iter().map(|(key,name,body)|{
            let events=task_events(db,&key,&target)?;
            Ok((key,name,body,events))
        }).collect::<Result<Vec<_>,api::Failure>>()
    }).await?;
    let mut written = vec![];
    let mut summaries = vec![];
    let mut failed = vec![];
    for (key, name, body, task_events) in projects {
        let notes = safe(&sections::summary_section(&body, None));
        let commits = commits(&key, &day).await;
        let mut data = Vec::new();
        if !task_events.is_empty() {
            data.push(format!("### Task changes\n{}", task_events.join("\n")));
        }
        if !commits.is_empty() {
            data.push(format!("### Commits\n{}", commits.join("\n")));
        }
        if !notes.trim().is_empty() {
            data.push(format!(
                "### The day's journal page (entries chats added, the user's notes)\n{}",
                notes.chars().take(6000).collect::<String>()
            ));
        }
        if data.is_empty() {
            continue;
        }
        let input = prompt(&format!("Project: {name}. Day: {day}."), &data.join("\n"));
        match write(
            &server,
            key,
            name.clone(),
            day.clone(),
            include_str!("project-prompt.txt"),
            input,
        )
        .await
        {
            Ok(summary) => {
                summaries.push(format!("### {name}\n{summary}"));
                written.push(name);
            }
            Err(error) => failed.push(json!({"project":name,"error":error})),
        }
    }
    let mut all = false;
    if !summaries.is_empty() {
        match write(
            &server,
            "__all__".into(),
            "all".into(),
            day.clone(),
            include_str!("all-prompt.txt"),
            prompt(&format!("Day: {day}."), &summaries.join("\n\n")),
        )
        .await
        {
            Ok(_) => all = true,
            Err(error) => failed.push(json!({"project":"all","error":error})),
        }
    }
    let result = json!({"day":day,"written":written,"failed":failed,"allProjects":all});
    let error = (!failed.is_empty()).then(|| {
        failed
            .iter()
            .map(|v| {
                format!(
                    "{}: {}",
                    v["project"].as_str().unwrap(),
                    v["error"].as_str().unwrap()
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
            .chars()
            .take(1000)
            .collect::<String>()
    });
    api::db(server.clone(), move |db| {
        db.execute(
            "INSERT OR REPLACE INTO journal_runs VALUES(?,?,?,?)",
            params![
                day,
                jiff::Timestamp::now().as_millisecond(),
                written.len() as i64,
                error
            ],
        )?;
        Ok(result)
    })
    .await
}

async fn commits(root: &str, day: &str) -> Vec<String> {
    let path = std::path::PathBuf::from(root);
    let repos = tokio::task::spawn_blocking(move || crate::git_repos::list_with_limit(&path, 5000))
        .await
        .unwrap_or(Value::Null);
    let Some(repos) = repos["repos"].as_array() else {
        return vec![];
    };
    let date = day.parse::<jiff::civil::Date>().unwrap();
    let zone = jiff::tz::TimeZone::system();
    let Ok(start) = super::fire(date, "00:00", zone.clone()) else {
        return vec![];
    };
    let Ok(end) = date.tomorrow().and_then(|d| super::fire(d, "00:00", zone)) else {
        return vec![];
    };
    let since = format!("--since=@{}", start.timestamp().as_second());
    let until = format!("--until=@{}", end.timestamp().as_second() - 1);
    let mut lines = Vec::new();
    for repo in repos {
        let Some(path) = repo["path"].as_str() else {
            continue;
        };
        let args = [
            "log",
            "--all",
            "--no-merges",
            &since,
            &until,
            "--max-count=60",
            "--format=%h%x09%an%x09%s",
        ];
        let Ok(Ok(log)) = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            crate::git::git(FsPath::new(path), &args),
        )
        .await
        else {
            continue;
        };
        for line in log.lines() {
            let mut fields = line.splitn(3, '\t');
            let (Some(hash), Some(author), Some(subject)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let prefix = if repos.len() > 1 {
                format!("{} ", repo["name"].as_str().unwrap_or(""))
            } else {
                String::new()
            };
            lines.push(format!(
                "- {prefix}{hash} {} ({})",
                safe(subject).chars().take(160).collect::<String>(),
                safe(author).chars().take(40).collect::<String>()
            ));
            if lines.len() == 60 {
                return lines;
            }
        }
    }
    lines
}

fn task_events(
    db: &rusqlite::Connection,
    key: &str,
    day: &str,
) -> Result<Vec<String>, api::Failure> {
    let date = day
        .parse::<jiff::civil::Date>()
        .map_err(|e| api::bad(e.to_string()))?;
    let zone = jiff::tz::TimeZone::system();
    let start = super::fire(date, "00:00", zone.clone())
        .map_err(|e| api::bad(e.to_string()))?
        .timestamp()
        .as_millisecond();
    let end = date
        .tomorrow()
        .and_then(|d| super::fire(d, "00:00", zone.clone()))
        .map_err(|e| api::bad(e.to_string()))?
        .timestamp()
        .as_millisecond();
    let mut stmt=db.prepare("SELECT h.task_id,h.at,h.kind,h.actor_label,h.reason,t.number,t.title
      FROM task_history h JOIN tasks t ON t.id=h.task_id WHERE h.project_key=?1 AND h.at>=?2 AND h.at<?3
      ORDER BY h.id LIMIT 80")?;
    let mut links = db.prepare(
        "SELECT ref FROM task_links WHERE task_id=? AND kind IN ('jira','pr') ORDER BY position",
    )?;
    let mut seen = std::collections::HashSet::new();
    let mut result = Vec::new();
    let mut rows = stmt.query(params![key, start, end])?;
    let clean = |s: &str, max: usize| {
        let flat = safe(s).split_whitespace().collect::<Vec<_>>().join(" ");
        if flat.chars().count() > max {
            format!("{}…", flat.chars().take(max - 1).collect::<String>())
        } else {
            flat
        }
    };
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let time = jiff::Timestamp::from_millisecond(row.get(1)?)
            .map_err(|e| api::bad(e.to_string()))?
            .to_zoned(zone.clone());
        let refs = if seen.insert(id.clone()) {
            let refs = links
                .query_map([id], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if refs.is_empty() {
                String::new()
            } else {
                format!(" [{}]", refs.join(", "))
            }
        } else {
            String::new()
        };
        let reason = row
            .get::<_, Option<String>>(4)?
            .filter(|s| !s.is_empty())
            .map(|s| format!(" — {}", clean(&s, 160)))
            .unwrap_or_default();
        result.push(format!(
            "- {:02}:{:02} #{} \"{}\"{}: {} by {}{}",
            time.hour(),
            time.minute(),
            row.get::<_, i64>(5)?,
            clean(&row.get::<_, String>(6)?, 120),
            refs,
            row.get::<_, String>(2)?,
            clean(&row.get::<_, String>(3)?, 40),
            reason
        ));
    }
    Ok(result)
}

#[cfg(test)]
mod caller_tests {
    use super::*;
    use crate::claude::one_shot_fake::FakeCli;

    /// TS `summarize` (`journal-startup.ts`): Haiku by `LOGS_AI_MODEL`, thinking off, on the account the router picks.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_summary_call_is_ts_summarize() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        crate::accounts::seed_claude_account(&server, "a1", "sk-ant-oat-test-token-p26");
        let cli = FakeCli::new(dir.path());
        write_with_cli(&server, &cli.path, "/p".into(), "p".into(), "2026-12-06".into(), "sys", "prompt".into())
            .await
            .unwrap();
        assert_eq!(cli.flag("--model").as_deref(), Some("claude-haiku-4-5"));
        assert!(cli.argv().iter().any(|a| a == "--thinking=disabled"), "{:?}", cli.argv());
        assert_eq!(cli.oauth_token().as_deref(), Some("sk-ant-oat-test-token-p26"));
    }
}

#[cfg(test)]
mod prompt_language_tests {
    const PROJECT: &str = include_str!("project-prompt.txt");
    const ALL: &str = include_str!("all-prompt.txt");

    /// The summary follows the language of the day's records, with English as the fallback: no install is told to
    /// write in one person's language.
    #[test]
    fn the_summary_prompts_follow_the_records_language_and_fall_back_to_english() {
        for prompt in [PROJECT, ALL] {
            assert!(!prompt.to_lowercase().contains("vietnamese"), "{prompt}");
            assert!(prompt.contains("When that is unclear, write in English."), "{prompt}");
            assert!(prompt.is_ascii() || !prompt.chars().any(|c| ('\u{0100}'..='\u{1EFF}').contains(&c)), "no fixed non-English labels: {prompt}");
        }
        for label in ["**Done**", "**Results**", "**Still open**"] {
            assert!(PROJECT.contains(label), "{label}");
        }
        for label in ["**Overview**", "**By project**"] {
            assert!(ALL.contains(label), "{label}");
        }
    }
}