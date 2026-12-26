//! `git_worktree`: what `ppm git worktree list/add/remove/prune`, `ppm git continue/abort` and `ppm git tag` do, through
//! the same git routes, called in-process. A project chat acts on its own project's repository; the Assistant names the
//! project. Listing worktrees is direct. Adding or removing a worktree, pruning, finishing or abandoning a stopped rebase
//! (or merge, cherry-pick, revert) and tagging a commit ask the user on a card first unless the chat's mode let the
//! command run unasked (`ask_first`). Adding asks too because it makes a new folder and branch wherever the path
//! points: the gate lives here, in the tool, so Claude and Codex ask the same one card.
use super::cli_tools::{answer, ask_first, opt_text, project_for, project_route, refuse, route_refusal, summary};
use crate::{api::Failure, assistant::project_tools::encode_component, Server};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const ACTIONS: [&str; 7] = ["list", "add", "remove", "prune", "continue", "abort", "tag"];

/// What a call asks git for, checked before anything runs.
#[derive(Debug, PartialEq)]
pub(super) struct Asked {
    pub action: &'static str,
    pub repo: Option<String>,
    pub path: Option<String>,
    pub branch: Option<String>,
    pub new_branch: Option<String>,
    pub force: bool,
    pub name: Option<String>,
    pub at: Option<String>,
}

pub(super) fn parse(args: &Value) -> Result<Asked, String> {
    let action = args["action"].as_str().and_then(|a| ACTIONS.iter().copied().find(|x| *x == a)).ok_or_else(|| {
        format!("`action` must be one of: {}.", ACTIONS.join(", "))
    })?;
    let text = |key: &str, max: usize| opt_text(args, key, max).map(|v| v.map(str::to_owned));
    let force = match args.get("force") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("`force` must be true or false.".into()),
    };
    let asked = Asked {
        action,
        repo: text("repo", 1024)?,
        path: text("path", 1024)?,
        branch: text("branch", 250)?,
        new_branch: text("new_branch", 250)?,
        force,
        name: text("name", 250)?,
        at: text("at", 64)?,
    };
    if matches!(action, "add" | "remove") && asked.path.is_none() {
        return Err(format!("`path` is required to {action} a worktree: the folder, absolute or relative to the repository."));
    }
    if action == "tag" && asked.name.is_none() {
        return Err("`name` is required to tag: the tag's name.".into());
    }
    Ok(asked)
}

/// `path.resolve`-like: `input` against `base`, `.` and `..` applied by name, so the route sees one plain absolute path.
fn resolve(base: &Path, input: &str) -> PathBuf {
    crate::tab_tools::terminal::resolve_path(base, Path::new(input))
}

pub(super) async fn call(s: &Server, caller_project: &str, caller: &str, args: &Value) -> Result<Value, Failure> {
    let asked = match parse(args) {
        Ok(a) => a,
        Err(e) => return Ok(refuse(&e)),
    };
    let (project, project_path) = match project_for(s, caller_project, args).await? {
        Ok(pair) => pair,
        Err(refusal) => return Ok(refusal),
    };
    // The repository: the project folder, or one inside it (the route checks it is inside and is a repository).
    let repo = asked.repo.as_deref().map(|r| resolve(Path::new(&project_path), r));
    let repo_dir = repo.clone().unwrap_or_else(|| PathBuf::from(&project_path));
    let query = repo.as_ref().map(|r| format!("?repo={}", encode_component(&r.to_string_lossy()))).unwrap_or_default();
    let target = asked.path.as_deref().map(|p| resolve(&repo_dir, p).to_string_lossy().into_owned());
    let route = |rest: &str| format!("{}{query}", project_route(&project, rest));
    let (method, rest, body) = match asked.action {
        "list" => ("GET", "git/worktrees", None),
        "add" => ("POST", "git/worktree/add", Some(json!({"path": target, "branch": asked.branch, "newBranch": asked.new_branch}))),
        "remove" => ("POST", "git/worktree/remove", Some(json!({"path": target, "force": asked.force}))),
        "prune" => ("POST", "git/worktree/prune", Some(json!({}))),
        "tag" => ("POST", "git/tag", Some(json!({"name": asked.name, "hash": asked.at}))),
        action => ("POST", if action == "abort" { "git/operation/abort" } else { "git/operation/continue" }, Some(json!({}))),
    };
    if let Some(card) = card_for(&asked, &project, &repo_dir, target.as_deref()) {
        let cli = cli_line(&asked, &project, target.as_deref());
        if let Err(refusal) = ask_first(s, caller_project, caller, "git_worktree", Some(&project), card, &cli).await? {
            return Ok(refusal);
        }
    }
    let res = crate::assistant::settings_route::dispatch(s, method, &route(rest), body.map(|b| b.to_string())).await;
    let Some(data) = res.data.clone().filter(|_| res.ok) else {
        return Ok(route_refusal(&format!("git {} did not run", asked.action), &res));
    };
    let mut out = json!({"ok": true, "action": asked.action, "project": project, "repo": repo_dir.to_string_lossy()});
    match asked.action {
        "list" => out["worktrees"] = data,
        "add" | "remove" => out["path"] = json!(target),
        "tag" => {
            out["name"] = json!(asked.name);
            out["result"] = data;
        }
        _ => out["result"] = data,
    }
    Ok(answer(&out))
}

/// The card an action asks on, or `None` for the direct one (`list`).
pub(super) fn card_for(asked: &Asked, project: &str, repo: &Path, target: Option<&str>) -> Option<Value> {
    let repo_text = repo.to_string_lossy().into_owned();
    let base = |extra: &[(&'static str, String)]| facts(project, &repo_text, extra);
    Some(match asked.action {
        "add" => summary(
            format!("Add the worktree {}", target.unwrap_or_default()),
            &base(&[
                ("Worktree", target.unwrap_or_default().to_owned()),
                ("New branch", asked.new_branch.clone().unwrap_or_default()),
                ("Branch", asked.branch.clone().unwrap_or_default()),
            ]),
            None,
        ),
        "remove" => summary(
            format!("Remove the worktree {}", target.unwrap_or_default()),
            &base(&[("Worktree", target.unwrap_or_default().to_owned()), ("Force", if asked.force { "yes".into() } else { String::new() })]),
            asked.force.then_some("Forced: changes not committed in that worktree are lost."),
        ),
        "prune" => summary("Forget the worktrees whose folders are gone".into(), &base(&[]), None),
        "continue" => summary("Finish the rebase, merge, cherry-pick or revert that stopped part way".into(), &base(&[]), None),
        "abort" => summary(
            "Abandon the rebase, merge, cherry-pick or revert that stopped part way".into(),
            &base(&[]),
            Some("Abandoning puts the branch back where it was before the operation started."),
        ),
        "tag" => summary(
            format!("Tag {} as {}", asked.at.as_deref().unwrap_or("the current commit"), asked.name.as_deref().unwrap_or_default()),
            &base(&[("Tag", asked.name.clone().unwrap_or_default()), ("Commit", asked.at.clone().unwrap_or_else(|| "HEAD".into()))]),
            None,
        ),
        _ => return None,
    })
}

/// The `ppm` command the action stands in for, as the chat's shell would have run it: what Full mode judges.
fn cli_line(asked: &Asked, project: &str, target: Option<&str>) -> String {
    let what = match asked.action {
        "add" => format!(
            "worktree add {}{}{}",
            target.unwrap_or_default(),
            asked.new_branch.as_deref().map(|b| format!(" -b {b}")).unwrap_or_default(),
            asked.branch.as_deref().map(|b| format!(" --branch {b}")).unwrap_or_default(),
        ),
        "remove" => format!("worktree remove {}{}", target.unwrap_or_default(), if asked.force { " --force" } else { "" }),
        "prune" => "worktree prune".into(),
        "tag" => format!("tag {}{}", asked.name.as_deref().unwrap_or_default(), asked.at.as_deref().map(|h| format!(" --at {h}")).unwrap_or_default()),
        other => other.to_owned(),
    };
    format!("ppm git {what} -p {project}")
}

/// The project and repository first, then what the action adds.
fn facts(project: &str, repo: &str, extra: &[(&'static str, String)]) -> Vec<(&'static str, String)> {
    let mut out = vec![("Project", project.to_owned()), ("Repository", repo.to_owned())];
    out.extend(extra.iter().cloned());
    out
}
