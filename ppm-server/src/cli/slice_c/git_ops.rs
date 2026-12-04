//! The `ppm git` commands that change something (`git-cmd-changes.ts`, `git-cmd-remote.ts`,
//! `git-cmd-branches.ts`, `git-cmd-stash-worktree.ts`): stage, unstage, discard, commit, undo,
//! fetch, pull, push, publish, branch, cherry-pick, revert, tag, abort, continue, stash and
//! worktree. Each calls the project's git route; paths are repository-relative.

use super::git::{fail, git_command, git_request, report, short7, Opts, REMOTE_TIMEOUT};
use super::project_ctx::{path_resolve, C_CYAN, C_DIM, C_GREEN, C_RESET, C_YELLOW};
use super::schedule::{js_num, slice16};
use crate::{
    cli::{
        client::CliClient,
        slice_d::{
            cmdr::{Cmd, Matches},
            js_field, js_truthy, pretty_json,
        },
    },
    schedules::definition::js_number_text,
};
use serde_json::{json, Map, Value};

/// A JSON body from the pairs a command was given: what JavaScript leaves `undefined` is left out.
fn body(pairs: Vec<(&str, Option<Value>)>) -> Value {
    let mut o = Map::new();
    for (k, v) in pairs {
        if let Some(v) = v {
            o.insert(k.to_owned(), v);
        }
    }
    Value::Object(o)
}

fn text(v: Option<&str>) -> Option<Value> {
    v.map(|s| json!(s))
}

pub(super) fn register(git: Cmd) -> Cmd {
    git.sub(git_command("stage <files...>", "Stage files (use \".\" to stage all)"))
        .sub(git_command("unstage <files...>", "Unstage files"))
        .sub(git_command("discard <files...>", "Throw away the files' unstaged changes; PPM keeps a copy to undo it"))
        .sub(
            git_command("commit", "Commit the staged changes")
                .opt("-m, --message <msg>", "Commit message (required unless --amend)")
                .opt("--amend", "Replace the last commit")
                .opt("--signoff", "Add a Signed-off-by line"),
        )
        .sub(
            Cmd::new("undo", "Undo a discard or the last commit")
                .sub(git_command("discard <id>", "Put back what a discard threw away (the id 'ppm git discard' printed)"))
                .sub(git_command("commit <hash>", "Undo the last commit, keeping its changes staged; refused if it was pushed")),
        )
        .sub(
            git_command("fetch", "Fetch from every remote, or one")
                .opt("--remote <name>", "Only this remote")
                .opt("--prune", "Drop remote-tracking branches the remote no longer has"),
        )
        .sub(git_command("pull", "Pull the current branch from its upstream").opt("--rebase", "Rebase instead of merging"))
        .sub(
            git_command("push", "Push the current branch, or a branch to a named remote")
                .opt("--remote <name>", "A remote the repository has (default: the branch's own)")
                .opt("--branch <name>", "The branch to push (needs --remote)"),
        )
        .sub(git_command("publish", "Push a branch with no upstream and make the remote branch its upstream"))
        .sub(
            Cmd::new("branch", "Branch operations")
                .sub(git_command("create <name>", "Create a branch and check it out").opt("--from <ref>", "Base ref (commit/branch/tag)"))
                .sub(
                    git_command("checkout <name>", "Switch to a branch, tag or commit")
                        .opt("--detach", "Check out the commit itself, on no branch")
                        .opt("--track", "For a remote branch: create the local branch that follows it"),
                )
                .sub(git_command("delete <name>", "Delete a branch").opt("-f, --force", "Delete it even when it is not merged"))
                .sub(git_command("merge <source>", "Merge a branch into the current branch")),
        )
        .sub(git_command("cherry-pick <hash>", "Apply one commit's change on the current branch"))
        .sub(git_command("revert <hash>", "Make a commit that undoes another"))
        .sub(git_command("tag <name>", "Tag the current commit, or another").opt("--at <hash>", "The commit to tag (default: HEAD)"))
        .sub(git_command("abort", "Abandon the merge, rebase, cherry-pick or revert that stopped part way"))
        .sub(git_command("continue", "Finish the merge, rebase, cherry-pick or revert that stopped part way"))
        .sub(
            Cmd::new("stash", "Save, list and restore stashes")
                .sub(
                    git_command("save", "Stash the working tree's changes")
                        .opt("-m, --message <msg>", "A message for the stash")
                        .opt("-u, --include-untracked", "Stash untracked files too"),
                )
                .sub(git_command("list", "List the stashes"))
                .sub(stash_action("apply", "Restore"))
                .sub(stash_action("pop", "Restore and delete"))
                .sub(stash_action("drop", "Delete")),
        )
        .sub(
            Cmd::new("worktree", "Linked worktrees")
                .sub(git_command("list", "List the repository's worktrees"))
                .sub(
                    git_command("add <path>", "Add a worktree beside the repository")
                        .opt("--branch <ref>", "An existing branch to check out in it")
                        .opt("-b, --new-branch <name>", "Create this branch for it"),
                )
                .sub(git_command("remove <path>", "Remove a linked worktree").opt("-f, --force", "Remove it even with uncommitted changes"))
                .sub(git_command("prune", "Forget worktrees whose folders are gone")),
        )
}

fn stash_action(action: &str, what: &str) -> Cmd {
    git_command(&format!("{action} <index>"), &format!("{what} stash@{{index}}")).opt(
        "--expect <hash>",
        "Act only if the stash at that index is still this one (its full hash, as 'stash list' prints)",
    )
}

pub(super) async fn run(c: &mut CliClient, o: &Opts, m: &Matches, path: &[&str]) {
    let arg = |i: usize| m.arg(i).unwrap_or_default();
    let files = || json!({ "files": m.args });
    match path {
        ["stage"] => {
            let data = git_request(c, "POST", o, "stage", Some(files()), Vec::new(), None).await;
            report(o, &data, &format!("{C_GREEN}Staged:{C_RESET} {}", m.args.join(", ")));
        }
        ["unstage"] => {
            let data = git_request(c, "POST", o, "unstage", Some(files()), Vec::new(), None).await;
            report(o, &data, &format!("{C_YELLOW}Unstaged:{C_RESET} {}", m.args.join(", ")));
        }
        ["discard"] => discard(c, o, m).await,
        ["commit"] => commit(c, o, m).await,
        ["undo", "discard"] => {
            let data = git_request(c, "POST", o, "discard/undo", Some(json!({ "id": arg(0) })), Vec::new(), None).await;
            report(o, &data, &format!("{C_GREEN}Restored{C_RESET} the discard {}", arg(0)));
        }
        ["undo", "commit"] => {
            let data = git_request(c, "POST", o, "commit/undo", Some(json!({ "hash": arg(0) })), Vec::new(), None).await;
            report(
                o,
                &data,
                &format!("{C_GREEN}Undid{C_RESET} {C_YELLOW}{}{C_RESET}; its changes are staged", short7(&js_field(&data, "hash"))),
            );
        }
        ["fetch"] => {
            let remote = m.value("--remote");
            let b = body(vec![("remote", text(remote)), ("prune", Some(json!(m.flag("--prune"))))]);
            let data = git_request(c, "POST", o, "fetch", Some(b), Vec::new(), Some(REMOTE_TIMEOUT)).await;
            report(o, &data, &format!("{C_GREEN}Fetched{C_RESET}{}", remote.map(|r| format!(" {r}")).unwrap_or_default()));
        }
        ["pull"] => {
            let b = json!({ "rebase": m.flag("--rebase") });
            let data = git_request(c, "POST", o, "pull", Some(b), Vec::new(), Some(REMOTE_TIMEOUT)).await;
            report(o, &data, &format!("{C_GREEN}Pulled successfully.{C_RESET}"));
        }
        ["push"] => {
            let b = body(vec![("remote", text(m.value("--remote"))), ("branch", text(m.value("--branch")))]);
            let data = git_request(c, "POST", o, "push", Some(b), Vec::new(), Some(REMOTE_TIMEOUT)).await;
            report(o, &data, &format!("{C_GREEN}Pushed successfully.{C_RESET}"));
        }
        ["publish"] => {
            let data = git_request(c, "POST", o, "publish", Some(json!({})), Vec::new(), Some(REMOTE_TIMEOUT)).await;
            report(
                o,
                &data,
                &format!("{C_GREEN}Published{C_RESET} {} to {}", js_field(&data, "branch"), js_field(&data, "remote")),
            );
        }
        ["branch", "create"] => {
            let b = body(vec![("name", Some(json!(arg(0)))), ("from", text(m.value("--from")))]);
            let data = git_request(c, "POST", o, "branch/create", Some(b), Vec::new(), None).await;
            report(o, &data, &format!("{C_GREEN}Created and checked out branch:{C_RESET} {C_CYAN}{}{C_RESET}", arg(0)));
        }
        ["branch", "checkout"] => {
            if m.flag("--detach") && m.flag("--track") {
                fail("Choose one of --detach and --track");
            }
            let mode = if m.flag("--detach") { "detach" } else if m.flag("--track") { "track" } else { "checkout" };
            let data = git_request(c, "POST", o, "checkout", Some(json!({ "ref": arg(0), "mode": mode })), Vec::new(), None).await;
            report(o, &data, &format!("{C_GREEN}Switched to:{C_RESET} {C_CYAN}{}{C_RESET}", arg(0)));
        }
        ["branch", "delete"] => {
            let b = json!({ "name": arg(0), "force": m.flag("--force") });
            let data = git_request(c, "POST", o, "branch/delete", Some(b), Vec::new(), None).await;
            report(o, &data, &format!("{C_GREEN}Deleted branch:{C_RESET} {C_CYAN}{}{C_RESET}", arg(0)));
        }
        ["branch", "merge"] => {
            let data = git_request(c, "POST", o, "merge", Some(json!({ "source": arg(0) })), Vec::new(), None).await;
            report(o, &data, &format!("{C_GREEN}Merged:{C_RESET} {C_CYAN}{}{C_RESET} into the current branch", arg(0)));
        }
        ["cherry-pick"] => {
            let data = git_request(c, "POST", o, "cherry-pick", Some(json!({ "hash": arg(0) })), Vec::new(), None).await;
            report(o, &data, &format!("{C_GREEN}Cherry-picked{C_RESET} {C_YELLOW}{}{C_RESET}", short7(arg(0))));
        }
        ["revert"] => {
            let data = git_request(c, "POST", o, "revert", Some(json!({ "hash": arg(0) })), Vec::new(), None).await;
            report(o, &data, &format!("{C_GREEN}Reverted{C_RESET} {C_YELLOW}{}{C_RESET}", short7(arg(0))));
        }
        ["tag"] => {
            let at = m.value("--at");
            let b = body(vec![("name", Some(json!(arg(0)))), ("hash", text(at))]);
            let data = git_request(c, "POST", o, "tag", Some(b), Vec::new(), None).await;
            let at = at.map(|h| format!(" at {}", short7(h))).unwrap_or_default();
            report(o, &data, &format!("{C_GREEN}Tagged{C_RESET} {C_CYAN}{}{C_RESET}{at}", arg(0)));
        }
        [action @ ("abort" | "continue")] => {
            let data = git_request(c, "POST", o, &format!("operation/{action}"), Some(json!({})), Vec::new(), None).await;
            let done = if *action == "abort" { "Abandoned" } else { "Continued" };
            report(o, &data, &format!("{C_GREEN}{done}{C_RESET} the {}", js_field(&data, "kind")));
        }
        ["stash", "save"] => {
            let b = body(vec![("message", text(m.value("--message"))), ("includeUntracked", Some(json!(m.flag("--include-untracked"))))]);
            let data = git_request(c, "POST", o, "stash", Some(b), Vec::new(), None).await;
            let line = if js_truthy(&data["stash"]) {
                format!("{C_GREEN}Stashed{C_RESET} as stash@{{{}}}", js_field(&data["stash"], "index"))
            } else {
                format!("{C_DIM}Nothing to stash.{C_RESET}")
            };
            report(o, &data, &line);
        }
        ["stash", "list"] => stash_list(c, o).await,
        ["stash", action] => stash_act(c, o, m, action).await,
        ["worktree", "list"] => worktree_list(c, o).await,
        ["worktree", "add"] => {
            let abs = path_resolve(arg(0)).to_string_lossy().into_owned();
            let b = body(vec![("path", Some(json!(abs))), ("branch", text(m.value("--branch"))), ("newBranch", text(m.value("--new-branch")))]);
            let data = git_request(c, "POST", o, "worktree/add", Some(b), Vec::new(), None).await;
            report(o, &data, &format!("{C_GREEN}Added worktree{C_RESET} {abs}"));
        }
        ["worktree", "remove"] => {
            let abs = path_resolve(arg(0)).to_string_lossy().into_owned();
            let b = json!({ "path": abs, "force": m.flag("--force") });
            let data = git_request(c, "POST", o, "worktree/remove", Some(b), Vec::new(), None).await;
            report(o, &data, &format!("{C_GREEN}Removed worktree{C_RESET} {abs}"));
        }
        ["worktree", "prune"] => {
            let data = git_request(c, "POST", o, "worktree/prune", Some(json!({})), Vec::new(), None).await;
            report(o, &data, &format!("{C_GREEN}Pruned{C_RESET} stale worktree records"));
        }
        other => unreachable!("not a git command: {other:?}"),
    }
}

async fn discard(c: &mut CliClient, o: &Opts, m: &Matches) {
    let data = git_request(c, "POST", o, "discard", Some(json!({ "files": m.args })), Vec::new(), None).await;
    let undo = if js_truthy(&data["undo"]) {
        format!(" {C_DIM}(undo: ppm git undo discard {}){C_RESET}", js_field(&data["undo"], "id"))
    } else {
        String::new()
    };
    let skipped = data["undo"]["skipped"].as_array().filter(|s| !s.is_empty());
    let lost = skipped
        .map(|s| {
            let names: Vec<String> = s.iter().map(|v| if v.is_null() { String::new() } else { crate::cli::slice_d::js_value_string(v) }).collect();
            format!("\n{C_YELLOW}Not kept, cannot be undone:{C_RESET} {}", names.join(", "))
        })
        .unwrap_or_default();
    report(o, &data, &format!("{C_GREEN}Discarded:{C_RESET} {}{undo}{lost}", m.args.join(", ")));
}

async fn commit(c: &mut CliClient, o: &Opts, m: &Matches) {
    let message = m.value("--message");
    let amend = m.flag("--amend");
    if !amend && !message.is_some_and(|s| !s.is_empty()) {
        fail("A commit needs a message: -m <msg>");
    }
    if !amend {
        let ch = git_request(c, "GET", o, "changes", None, Vec::new(), None).await;
        let any_staged = ch["files"].as_array().is_some_and(|f| f.iter().any(|f| js_truthy(&f["staged"])));
        if !any_staged {
            fail("Nothing to commit. Stage files first with: ppm git stage <files>");
        }
    }
    let b = body(vec![("message", text(message)), ("amend", Some(json!(amend))), ("signoff", Some(json!(m.flag("--signoff"))))]);
    let data = git_request(c, "POST", o, "commit", Some(b), Vec::new(), None).await;
    let quoted = message.filter(|s| !s.is_empty()).map(|s| format!(" \"{s}\"")).unwrap_or_default();
    report(o, &data, &format!("{C_GREEN}Committed:{C_RESET} {C_YELLOW}{}{C_RESET}{quoted}", short7(&js_field(&data, "hash"))));
}

// ---- stash

async fn stash_list(c: &mut CliClient, o: &Opts) {
    let list = git_request(c, "GET", o, "stashes", None, Vec::new(), None).await;
    if o.json {
        println!("{}", pretty_json(&list));
        return;
    }
    let entries = list.as_array().map(Vec::as_slice).unwrap_or(&[]);
    if entries.is_empty() {
        println!("{C_DIM}No stashes.{C_RESET}");
        return;
    }
    for s in entries {
        let branch = if js_truthy(&s["branch"]) { format!("{C_CYAN}{}{C_RESET} ", js_field(s, "branch")) } else { String::new() };
        println!("stash@{{{}}} {C_YELLOW}{}{C_RESET} {branch}{}", js_field(s, "index"), js_field(s, "hash"), js_field(s, "message"));
    }
}

/// A stash is acted on by index *and* hash: indexes shift whenever a stash is made or dropped, so the
/// hash read here (or the one `--expect` names) is checked again right before git runs.
async fn stash_act(c: &mut CliClient, o: &Opts, m: &Matches, action: &str) {
    let index = m.arg(0).unwrap_or_default();
    let n = js_num(index);
    if !n.is_finite() || n.fract() != 0.0 || n < 0.0 {
        fail(&format!("Not a stash index: {index}"));
    }
    let shown = js_number_text(n);
    let mut hash = m.value("--expect").map(str::to_lowercase).filter(|h| !h.is_empty());
    if hash.is_none() {
        let list = git_request(c, "GET", o, "stashes", None, Vec::new(), None).await;
        let found = list.as_array().and_then(|l| l.iter().find(|s| s["index"].as_f64() == Some(n)));
        match found {
            Some(s) => hash = Some(js_field(s, "hash")),
            None => fail(&format!("There is no stash@{{{shown}}}")),
        }
    }
    let n_json = if n < 9_007_199_254_740_992.0 { json!(n as i64) } else { json!(n) };
    let b = json!({ "index": n_json, "hash": hash.unwrap_or_default() });
    let data = git_request(c, "POST", o, &format!("stash/{action}"), Some(b), Vec::new(), None).await;
    let note = if data["indexRestored"] == json!(false) {
        format!(" {C_YELLOW}(its staged changes came back unstaged){C_RESET}")
    } else {
        String::new()
    };
    let verb = match action {
        "drop" => "Dropped",
        "pop" => "Popped",
        _ => "Applied",
    };
    report(o, &data, &format!("{C_GREEN}{verb}{C_RESET} stash@{{{shown}}}{note}"));
}

// ---- worktree

async fn worktree_list(c: &mut CliClient, o: &Opts) {
    let list = git_request(c, "GET", o, "worktrees", None, Vec::new(), None).await;
    if o.json {
        println!("{}", pretty_json(&list));
        return;
    }
    for w in list.as_array().map(Vec::as_slice).unwrap_or(&[]) {
        let flags: Vec<&str> = [("isMain", "main"), ("isDetached", "detached"), ("locked", "locked"), ("prunable", "prunable")]
            .iter()
            .filter(|(k, _)| js_truthy(&w[*k]))
            .map(|(_, name)| *name)
            .collect();
        let branch = if js_truthy(&w["branch"]) { js_field(w, "branch") } else { slice16(&js_field(w, "head"), 7) };
        let flags = if flags.is_empty() { String::new() } else { format!(" {C_DIM}({}){C_RESET}", flags.join(", ")) };
        println!("{} {C_CYAN}{branch}{C_RESET}{flags}", js_field(w, "path"));
    }
}
