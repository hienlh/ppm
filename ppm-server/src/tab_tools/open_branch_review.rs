//! `open_branch_review` (`branch-review-tool.ts` of the pinned reference): the Branch Review tab on the pair of refs the AI names, on the
//! user's device, so work just finished on a branch is reviewed file by file in PPM instead of being summarised in the chat.
//!
//! Everything that can be wrong is found here, on the host, before a tab opens: a ref that names nothing, a project folder holding several
//! repositories, a branch with no base to measure it by. The comparison is run once here too, so the AI learns what the user is looking at
//! and how much of its work the review leaves out because it is not committed.
use super::open::{device_error, project_of};
use crate::{
    api::Failure,
    assistant::device_broker::{tab_open_broker, Outcome},
    mcp_http::text_result,
    Server,
};
use serde_json::{json, Value};
use std::{
    path::{Component, Path, PathBuf},
    time::Duration,
};

pub(super) const TOOLS: [&str; 1] = ["open_branch_review"];

/// How long a device has to say the tab is open.
const WAIT: Duration = Duration::from_millis(8_000);

/// `git` as the reference's `runGit` runs it here: no optional locks, and `(succeeded, trimmed stdout)`.
async fn git(repo: &Path, args: &[&str]) -> (bool, String) {
    match tokio::process::Command::new("git")
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .current_dir(repo)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
    {
        Ok(o) => (o.status.success(), String::from_utf8_lossy(&o.stdout).trim().to_owned()),
        Err(_) => (false, String::new()),
    }
}

/// An optional ref argument: absent, or one the git routes accept.
fn ref_arg(value: &Value, label: &str) -> Result<Option<String>, String> {
    match value {
        Value::Null => Ok(None),
        Value::String(s) if s.trim().is_empty() => Ok(None),
        Value::String(s) => crate::git::checked_ref(s, label, axum::http::StatusCode::BAD_REQUEST)
            .map(|v| Some(v.to_owned()))
            .map_err(|_| format!("`{label}` is not a valid branch name: \"{}\".", s.trim().chars().take(200).collect::<String>())),
        _ => Err(format!("`{label}` must be a branch name.")),
    }
}

#[derive(Debug)]
struct Repo {
    path: PathBuf,
    relative: String,
}

/// `path.resolve`: a path made absolute against `base`, with `.` and `..` folded away (no symlinks followed).
fn resolve(base: &Path, path: &str) -> PathBuf {
    let joined = if Path::new(path).is_absolute() { PathBuf::from(path) } else { base.join(path) };
    let mut out = PathBuf::new();
    for part in joined.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The repository to review: the one named, else the project when it is one, else the only one in it.
fn pick_repo(repos: Vec<Repo>, project: &Path, asked: &Value) -> Result<Repo, String> {
    let list = |repos: &[Repo]| repos.iter().map(|r| r.relative.as_str()).collect::<Vec<_>>().join(", ");
    if !matches!(asked, Value::Null) && *asked != "" {
        let Some(text) = asked.as_str() else { return Err("`repo` must be a folder path.".into()) };
        let raw = crate::basic::appearance::js_trim(text).trim_end_matches(['/', '\\']);
        let absolute = resolve(project, raw);
        let found = repos.iter().position(|r| r.path == absolute || r.relative == raw);
        return match found {
            Some(i) => Ok(repos.into_iter().nth(i).expect("found")),
            None if repos.is_empty() => Err("The project folder holds no git repository.".into()),
            None => Err(format!("{text} is not one of the project's repositories. They are: {}.", list(&repos))),
        };
    }
    match repos.len() {
        1 => Ok(repos.into_iter().next().expect("one")),
        0 => Err("The project folder holds no git repository.".into()),
        _ => Err(format!("The project folder holds several repositories; pass `repo`, one of: {}.", list(&repos))),
    }
}

/// The branch a review is measured against when none is named, as the tab picks it: main, else master.
async fn default_base(repo: &Path, head: &str) -> Result<String, String> {
    let (_, out) = git(repo, &["for-each-ref", "--format=%(refname:short)", "refs/heads"]).await;
    let local: Vec<&str> = out.split('\n').filter(|n| !n.is_empty() && *n != head).collect();
    if let Some(b) = local.iter().find(|b| **b == "main").or_else(|| local.iter().find(|b| **b == "master")) {
        return Ok((*b).to_owned());
    }
    Err(if local.is_empty() {
        format!("{head} is the repository's only branch, so there is nothing to compare it with; pass `base`.")
    } else {
        format!("This repository has no main or master branch; pass `base`, such as {}.", local.iter().take(5).copied().collect::<Vec<_>>().join(", "))
    })
}

/// `n.toLocaleString("en-US")`.
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn plural(n: u64, one: &str) -> String {
    format!("{} {}", grouped(n), if n == 1 { one.to_owned() } else { format!("{one}s") })
}

fn repos_of(project: &Path) -> (bool, Vec<Repo>) {
    let found = crate::git_repos::list(project);
    let root_is_repo = found["rootIsRepo"] == true;
    let repos = found["repos"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|r| Some(Repo { path: PathBuf::from(r["path"].as_str()?), relative: r["relative"].as_str()?.to_owned() }))
                .collect()
        })
        .unwrap_or_default();
    (root_is_repo, repos)
}

fn summary_line(head: &str, base: &str, listed: u64, additions: u64, deletions: u64, omitted: u64) -> String {
    if listed == 0 {
        format!("{head} has no changes since it branched from {base}: the review is empty.")
    } else {
        format!(
            "{} changed, +{} −{}{}",
            plural(listed, "file"),
            grouped(additions),
            grouped(deletions),
            if omitted > 0 { format!(" ({} past the tab's limit are not listed).", plural(omitted, "file")) } else { ".".to_owned() }
        )
    }
}

pub(super) async fn call(s: &Server, session: &str, args: &Value) -> Result<Value, Failure> {
    let Some(project) = project_of(s, session).await? else {
        return Ok(text_result("This chat is not in a PPM project, so there is no repository to review.", true));
    };
    let base_arg = match ref_arg(&args["base"], "base") {
        Ok(v) => v,
        Err(e) => return Ok(text_result(&e, true)),
    };
    let head_arg = match ref_arg(&args["head"], "head") {
        Ok(v) => v,
        Err(e) => return Ok(text_result(&e, true)),
    };

    let project_path = PathBuf::from(&project.path);
    let scan_path = project_path.clone();
    let (root_is_repo, repos) = tokio::task::spawn_blocking(move || repos_of(&scan_path)).await.unwrap_or((false, vec![]));
    let repo = match pick_repo(repos, &project_path, &args["repo"]) {
        Ok(r) => r,
        Err(e) => return Ok(text_result(&e, true)),
    };
    let where_ = if root_is_repo { String::new() } else { format!(" in {}", repo.relative) };

    let (on_branch, current) = git(&repo.path, &["symbolic-ref", "--short", "-q", "HEAD"]).await;
    let checked_out = on_branch.then_some(current);
    let Some(head) = head_arg.or_else(|| checked_out.clone()) else {
        return Ok(text_result(&format!("No branch is checked out{where_} (a detached HEAD); pass `head`."), true));
    };
    let base = match base_arg {
        Some(b) => b,
        None => match default_base(&repo.path, &head).await {
            Ok(b) => b,
            Err(e) => return Ok(text_result(&e, true)),
        },
    };
    for r in [&base, &head] {
        if !git(&repo.path, &["rev-parse", "--verify", "--quiet", &format!("{r}^{{commit}}")]).await.0 {
            return Ok(text_result(&format!("No branch or commit is named {r}{where_}."), true));
        }
    }

    let diff = match crate::git::branch_diff(&repo.path, &base, &head, "three-dot").await {
        Ok(d) => d,
        Err(e) => return Ok(text_result(&format!("Could not compare {head} with {base}{where_}: {}", e.1.trim()), true)),
    };

    let request = json!({
        "tool": "open_branch_review",
        "projectName": project.name,
        "repo": if root_is_repo { Value::Null } else { json!(repo.path) },
        "base": base,
        "head": head,
    });
    match tab_open_broker().request(session, &request, Some(WAIT), None).await {
        Outcome::Failed { reason, message } => {
            let hint = if reason.as_str() == "no-device" {
                format!(" The user can open it from Source Control → Branch Review, with {base} as the base and {head} to review.")
            } else {
                String::new()
            };
            return Ok(text_result(&format!("{message}{hint}"), true));
        }
        Outcome::Answered(result) if result["opened"] != true => {
            return Ok(text_result(&format!("The user's device could not open Branch Review: {}", device_error(result["error"].as_str())), true));
        }
        Outcome::Answered(_) => {}
    }

    let files = diff["files"].as_array().cloned().unwrap_or_default();
    let additions: u64 = files.iter().map(|f| f["additions"].as_u64().unwrap_or(0)).sum();
    let deletions: u64 = files.iter().map(|f| f["deletions"].as_u64().unwrap_or(0)).sum();
    let omitted = diff["omitted"].as_u64().unwrap_or(0);
    let listed = files.len() as u64 + omitted;
    let merge_base = diff["mergeBase"].as_str().unwrap_or_default();
    let mut lines = vec![
        format!("Opened Branch Review{where_} on the user's device: {head} against {base} (merge base {}).", merge_base.chars().take(7).collect::<String>()),
        summary_line(&head, &base, listed, additions, deletions, omitted),
    ];
    if checked_out.as_deref() == Some(head.as_str()) {
        let (ok, out) = git(&repo.path, &["status", "--porcelain=v1", "--untracked-files=normal"]).await;
        let pending = if ok { out.split('\n').filter(|l| !l.is_empty()).count() as u64 } else { 0 };
        if pending > 0 {
            lines.push(format!(
                "{} in the working tree {} changes not committed to {head}, which the review does not show. Commit them and call again if they belong in it.",
                plural(pending, "file"),
                if pending == 1 { "has" } else { "have" }
            ));
        }
    }
    Ok(text_result(&lines.join("\n"), false))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(path: &str, relative: &str) -> Repo {
        Repo { path: PathBuf::from(path), relative: relative.into() }
    }

    #[test]
    fn numbers_are_grouped_like_en_us() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1_000), "1,000");
        assert_eq!(grouped(1_234_567), "1,234,567");
        assert_eq!(plural(1, "file"), "1 file");
        assert_eq!(plural(2_000, "file"), "2,000 files");
    }

    #[test]
    fn a_ref_is_optional_and_a_bad_one_is_named() {
        assert_eq!(ref_arg(&Value::Null, "base"), Ok(None));
        assert_eq!(ref_arg(&json!("  "), "base"), Ok(None));
        assert_eq!(ref_arg(&json!(" feature/x "), "head"), Ok(Some("feature/x".into())));
        assert_eq!(ref_arg(&json!(5), "base"), Err("`base` must be a branch name.".into()));
        assert_eq!(ref_arg(&json!("a..b"), "head"), Err("`head` is not a valid branch name: \"a..b\".".into()));
    }

    #[test]
    fn the_repository_is_the_one_named_else_the_only_one() {
        let project = Path::new("/work");
        let two = || vec![repo("/work/a", "a"), repo("/work/b", "b")];
        assert_eq!(pick_repo(two(), project, &json!("b/")).unwrap().relative, "b");
        assert_eq!(pick_repo(two(), project, &json!("/work/a")).unwrap().relative, "a");
        assert_eq!(pick_repo(two(), project, &json!("x/../a")).unwrap().relative, "a");
        assert_eq!(pick_repo(two(), project, &json!("c")).unwrap_err(), "c is not one of the project's repositories. They are: a, b.");
        assert_eq!(pick_repo(two(), project, &Value::Null).unwrap_err(), "The project folder holds several repositories; pass `repo`, one of: a, b.");
        assert_eq!(pick_repo(vec![repo("/work/a", "a")], project, &json!("")).unwrap().relative, "a");
        assert_eq!(pick_repo(vec![], project, &Value::Null).unwrap_err(), "The project folder holds no git repository.");
        assert_eq!(pick_repo(vec![], project, &json!("a")).unwrap_err(), "The project folder holds no git repository.");
        assert_eq!(pick_repo(two(), project, &json!(3)).unwrap_err(), "`repo` must be a folder path.");
    }

    #[test]
    fn zero_change_review_names_head_and_base_like_ts_76b70b9d1() {
        assert_eq!(
            summary_line("feature/x", "main", 0, 0, 0, 0),
            "feature/x has no changes since it branched from main: the review is empty."
        );
        assert_eq!(
            summary_line("feature/x", "main", 3, 1200, 45, 0),
            "3 files changed, +1,200 −45."
        );
        assert_eq!(
            summary_line("feature/x", "main", 25, 10, 2, 5),
            "25 files changed, +10 −2 (5 files past the tab's limit are not listed)."
        );
    }
}
