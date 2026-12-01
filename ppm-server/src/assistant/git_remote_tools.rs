//! The git tools that reach a remote or move HEAD: `git_sync` (fetch, pull, push), `git_branch` (create, switch, delete) and
//! `git_stash` (`assistant-git-remote-tools.ts`, `assistant-git-branch-delete-tool.ts`, pin `b22b8718`). Never a force push or a
//! rebase other than pull's. Remotes are named, never shown by URL. A push is a hard limit: it asks even in Full mode.
use super::family::{int_arg, text, Ctx};
use super::git_cards::{self as cards};
use super::git_support::{hooks_present, publish_target, upstream_push_target, PushTarget};
use super::git_tools::{
    card_target, git_route, labelled, opt_bool, opt_string, ref_arg, route_error, route_fail, stale, Scope, BRANCH, STASH, SYNC,
};
use super::settings_write::{Answer, Refusal};
use serde_json::{json, Map, Value};
use std::path::Path;

/// Why a push asks even when the Assistant is in Full mode.
const PUSH_HARD_LIMIT: &str = "a push sends commits off this machine";

/// What a pull or push leaves behind, read back so the agent hears about a conflict or a new state.
async fn after_state(ctx: &Ctx<'_>, scope: &Scope) -> Map<String, Value> {
    let mut out = Map::new();
    if let Ok(c) = ctx.read_changes(scope).await {
        let b = &c["branch"];
        out.insert("branch".into(), json!({"name":b["head"],"upstream":b["upstream"],"ahead":b["ahead"],"behind":b["behind"]}));
        out.insert("operation".into(), c["operation"].clone());
    }
    out
}
fn head_signature(c: &Value) -> Value {
    json!([c["branch"]["head"], c["branch"]["oid"], c["branch"]["upstream"]])
}
async fn push_target(scope: &Scope, publish: bool) -> Result<PushTarget, String> {
    if publish { publish_target(Path::new(&scope.path)).await } else { upstream_push_target(Path::new(&scope.path)).await }
}
fn merged(scope: &Scope, base: Value, extra: Map<String, Value>) -> Value {
    let mut v = labelled(scope, base);
    if let Value::Object(m) = &mut v {
        m.extend(extra);
    }
    v
}

pub(crate) async fn sync(ctx: &Ctx<'_>, args: &Value) -> Answer {
    let action = match args.get("action").and_then(Value::as_str) {
        Some(a @ ("fetch" | "pull" | "push")) => a,
        _ => return text("`action` must be \"fetch\", \"pull\" or \"push\"."),
    };
    let rebase = opt_bool(args.get("rebase"), "rebase").or_else(|e| text(e))?;
    if rebase && action != "pull" {
        return text("`rebase` applies to a pull only.");
    }
    let scope = ctx.scope_or_refuse(args).await?;
    let changes = ctx.read_changes(&scope).await?;
    let branch = &changes["branch"];
    let target = card_target(&scope, &changes);
    let mut input = labelled(&scope, json!({"action":action}));
    if rebase {
        input["rebase"] = json!(true);
    }
    if branch["hasRemote"] != true {
        return text("This repository has no remote.");
    }
    let ahead = branch["ahead"].as_u64().unwrap_or(0);
    let behind = branch["behind"].as_u64().unwrap_or(0);

    if action == "fetch" {
        ctx.ask_first(SYNC, input, cards::fetch(&target)).await?;
        let res = ctx.git_call("POST", git_route(&scope, "fetch", &[]), Some(json!({}))).await;
        if !res.ok {
            return route_fail("The fetch failed", &res);
        }
        return Ok(merged(&scope, json!({"fetched":true}), after_state(ctx, &scope).await));
    }

    let Some(head) = branch["head"].as_str() else { return text("HEAD is detached; switch to a branch first (git_branch).") };
    if changes["operation"].is_object() {
        return text(format!("A {} is under way; finish or abort it first (git_history continue or abort).", changes["operation"]["kind"].as_str().unwrap_or_default()));
    }
    let upstream = branch["upstream"].as_str();

    if action == "pull" {
        let Some(up) = upstream else { return text(format!("{head} has no upstream to pull from.")) };
        if branch["upstreamGone"] == true {
            return text(format!("{head}'s upstream {up} no longer exists on the remote."));
        }
        ctx.ask_first(SYNC, input, cards::pull(&target, up, ahead, behind, rebase)).await?;
        let res = ctx.git_call("POST", git_route(&scope, "pull", &[]), Some(json!({"rebase":rebase}))).await;
        // A pull that stopped on a conflict fails and has still changed the tree: report both.
        let after = after_state(ctx, &scope).await;
        if !res.ok {
            return text(format!("{}\nNow: {}", route_error("The pull failed", &res), Value::Object(after)));
        }
        return Ok(merged(&scope, json!({"pulled":true}), after));
    }

    // Push. A gone upstream is pushed to as configured, which recreates it; no upstream publishes.
    let publish = upstream.is_none();
    if !publish && branch["upstreamGone"] != true && ahead == 0 {
        return text(format!("{head} has nothing to push to {}.", upstream.unwrap_or_default()));
    }
    let to = match push_target(&scope, publish).await {
        Ok(t) => t,
        Err(e) => return text(e),
    };
    let last = &changes["lastCommit"];
    let head_commit = last.is_object().then(|| (last["hash"].as_str().unwrap_or_default().to_owned(), last["subject"].as_str().unwrap_or_default().to_owned()));
    let card = cards::push(&target, upstream, &to, ahead, behind, head_commit.as_ref().map(|(h, s)| (h.as_str(), s.as_str())));
    ctx.approve_for(SYNC, input, card, json!({"project":scope.project}), Some(PUSH_HARD_LIMIT.into())).await?;
    // The user approved pushing these commits there: anything that moved HEAD or the target since would push other commits, or
    // push them somewhere else.
    let again = ctx.read_changes(&scope).await?;
    let to_again = push_target(&scope, publish).await;
    if head_signature(&again) != head_signature(&changes) || to_again.as_ref().ok() != Some(&to) {
        return Err(stale(SYNC, "The branch, its last commit, its upstream or the remote it pushes to changed while the card waited."));
    }
    // A push names the remote and the full refspec the card showed, so the repository's push configuration (a push remote,
    // `push.default = matching`, a forced `remote.<r>.push`, a mirror) cannot send it anywhere else.
    let res = if publish {
        ctx.git_call("POST", git_route(&scope, "publish", &[]), Some(json!({}))).await
    } else {
        ctx.git_call("POST", git_route(&scope, "push", &[]), Some(json!({"remote":to.remote,"branch":to.refspec}))).await
    };
    if !res.ok {
        return route_fail(if publish { "Publishing failed" } else { "The push failed" }, &res);
    }
    let mut extra = Map::new();
    if publish {
        extra.insert("published".into(), res.data.clone().unwrap_or(Value::Null));
    }
    extra.extend(after_state(ctx, &scope).await);
    Ok(merged(&scope, json!({"pushed":true}), extra))
}

pub(crate) async fn branch(ctx: &Ctx<'_>, args: &Value) -> Answer {
    let action = match args.get("action").and_then(Value::as_str) {
        Some(a @ ("create" | "switch" | "delete")) => a,
        _ => return text("`action` must be \"create\", \"switch\" or \"delete\"."),
    };
    let name = ref_arg(args.get("name"), "name").or_else(|e| text(e))?;
    let from = match args.get("from") {
        None | Some(Value::Null) => None,
        v => Some(ref_arg(v, "from").or_else(|e| text(e))?),
    };
    if from.is_some() && action != "create" {
        return text("`from` applies to create only.");
    }
    if args.get("force").is_some_and(|f| !f.is_null()) && action != "delete" {
        return text("`force` applies to delete only.");
    }
    if action == "delete" {
        return branch_delete(ctx, args, &name).await;
    }
    let scope = ctx.scope_or_refuse(args).await?;
    let changes = ctx.read_changes(&scope).await?;
    let list = ctx.git_call("GET", git_route(&scope, "branches", &[]), None).await;
    let Some(rows) = list.data.as_ref().and_then(Value::as_array).filter(|_| list.ok) else { return route_fail("PPM could not list the branches", &list) };
    let local: Vec<&str> = rows.iter().filter(|b| b["remote"] != true).filter_map(|b| b["name"].as_str()).collect();
    let remote: Vec<String> = rows
        .iter()
        .filter(|b| b["remote"] == true)
        .filter_map(|b| b["name"].as_str())
        .map(|n| n.strip_prefix("remotes/").unwrap_or(n).to_owned())
        .filter(|n| !n.ends_with("/HEAD"))
        .collect();
    let target = card_target(&scope, &changes);
    let uncommitted = changes["files"].as_array().map_or(0, Vec::len);
    let mut input = labelled(&scope, json!({"action":action,"name":name}));
    if let Some(f) = &from {
        input["from"] = json!(f);
    }

    if action == "create" {
        if local.contains(&name.as_str()) {
            return text(format!("A branch named {name} already exists; switch to it instead."));
        }
        ctx.ask_first(BRANCH, input, cards::branch(&target, "create", &name, from.as_deref(), None, uncommitted)).await?;
        let mut body = json!({"name":name});
        if let Some(f) = &from {
            body["from"] = json!(f);
        }
        let res = ctx.git_call("POST", git_route(&scope, "branch/create", &[]), Some(body)).await;
        if !res.ok {
            return route_fail("Creating the branch failed", &res);
        }
        return Ok(labelled(&scope, json!({"created":name,"current":name})));
    }

    if changes["branch"]["head"] == name.as_str() {
        return text(format!("{name} is already checked out."));
    }
    // A local branch is checked out; a branch only on a remote gets a local one following it.
    let (body, tracks, local_name);
    if local.contains(&name.as_str()) {
        body = json!({"ref":name,"mode":"checkout"});
        tracks = None;
        local_name = name.clone();
    } else {
        let exact = remote.iter().find(|r| **r == name).cloned();
        let matches: Vec<String> = match exact {
            Some(e) => vec![e],
            None => remote.iter().filter(|r| r.split_once('/').map_or(r.as_str(), |(_, rest)| rest) == name).cloned().collect(),
        };
        let chosen = if matches.len() == 1 { Some(matches[0].clone()) } else { matches.iter().find(|m| m.starts_with("origin/")).cloned() };
        let Some(chosen) = chosen else {
            return text(if matches.is_empty() {
                format!("There is no branch named {name}, locally or on a remote. Fetch first, or create it.")
            } else {
                format!("{name} exists on several remotes ({}); name one, e.g. \"{}\".", matches.join(", "), matches[0])
            });
        };
        local_name = chosen.split_once('/').map_or(chosen.clone(), |(_, rest)| rest.to_owned());
        // `origin/+main` passes as a name, but the local branch it would create is `+main`.
        if local_name.starts_with('+') {
            return text(format!("A branch name may not start with \"+\": {local_name}."));
        }
        if local.contains(&local_name.as_str()) {
            body = json!({"ref":local_name,"mode":"checkout"});
            tracks = None;
        } else {
            body = json!({"ref":chosen,"mode":"track"});
            tracks = Some(chosen);
        }
    }
    ctx.ask_first(BRANCH, input, cards::branch(&target, "switch", &local_name, None, tracks.as_deref(), uncommitted)).await?;
    let res = ctx.git_call("POST", git_route(&scope, "checkout", &[]), Some(body)).await;
    if !res.ok {
        return route_fail("Switching failed (git refuses when uncommitted changes would be overwritten)", &res);
    }
    let mut extra = Map::new();
    if let Some(t) = &tracks {
        extra.insert("tracks".into(), json!(t));
    }
    Ok(merged(&scope, json!({"current":local_name}), extra))
}

/// The repository's state and the local branch `name`'s full commit, from PPM's routes.
async fn find_branch(ctx: &Ctx<'_>, scope: &Scope, name: &str) -> Result<(Value, String), Refusal> {
    let changes = ctx.read_changes(scope).await?;
    let refs = ctx.git_call("GET", git_route(scope, "refs", &[]), None).await;
    let Some(rows) = refs.data.as_ref().and_then(Value::as_array).filter(|_| refs.ok) else { return route_fail("PPM could not list the branches", &refs) };
    match rows.iter().find(|r| r["type"] == "branch" && r["name"] == name) {
        Some(b) => Ok((changes, b["hash"].as_str().unwrap_or_default().to_owned())),
        None => text(format!("There is no local branch named {name}. See git_branches.")),
    }
}

/// `git_branch` with `action: "delete"`: one local branch, never the one checked out. The card names the commit the branch points
/// at, and the answer repeats it, so a deleted branch can be made again from it. After the user answers, the branch must still
/// point at that commit and still not be checked out, or nothing is deleted.
async fn branch_delete(ctx: &Ctx<'_>, args: &Value, name: &str) -> Answer {
    let force = opt_bool(args.get("force"), "force").or_else(|e| text(e))?;
    let scope = ctx.scope_or_refuse(args).await?;
    let (changes, commit) = find_branch(ctx, &scope, name).await?;
    if changes["branch"]["head"] == name {
        return text(format!("{name} is the branch checked out; switch to another branch first."));
    }
    let mut input = labelled(&scope, json!({"action":"delete","name":name}));
    if force {
        input["force"] = json!(true);
    }
    // Deleting a branch rewrites refs only, so the one hook it can run is the ref-update one.
    let hooks = hooks_present(Path::new(&scope.path), &["reference-transaction"]).await;
    ctx.ask_first(BRANCH, input, cards::branch_delete(&card_target(&scope, &changes), name, &commit, force, hooks.as_ref())).await?;
    let (after, after_commit) = find_branch(ctx, &scope, name).await?;
    if after_commit != commit || after["branch"]["head"] == name {
        return Err(stale(BRANCH, &format!("{name} moved to another commit, or was checked out, while the card waited.")));
    }
    let res = ctx.git_call("POST", git_route(&scope, "branch/delete", &[]), Some(json!({"name":name,"force":force}))).await;
    if !res.ok {
        return route_fail(if force { "Deleting the branch failed" } else { "Deleting the branch failed (git refuses a branch that is not merged)" }, &res);
    }
    Ok(labelled(&scope, json!({"deleted":name,"commit":commit,"note":format!("To bring it back: git_branch create with name {name} and from {commit}.")})))
}

pub(crate) async fn stash(ctx: &Ctx<'_>, args: &Value) -> Answer {
    let action = match args.get("action").and_then(Value::as_str) {
        Some(a @ ("save" | "apply" | "pop" | "drop")) => a,
        _ => return text("`action` must be \"save\", \"apply\", \"pop\" or \"drop\"."),
    };
    let scope = ctx.scope_or_refuse(args).await?;
    let changes = ctx.read_changes(&scope).await?;
    let target = card_target(&scope, &changes);

    if action == "save" {
        let message = opt_string(args.get("message"), "message", 2000).or_else(|e| text(e))?;
        let untracked = opt_bool(args.get("includeUntracked"), "includeUntracked").or_else(|e| text(e))?;
        if changes["truncated"] == true {
            return text("This repository has too many changes for a card to list them all; stash from PPM.");
        }
        let files: Vec<String> = changes["files"].as_array().into_iter().flatten().filter(|f| f["untracked"] != true || untracked).filter_map(|f| f["path"].as_str().map(str::to_owned)).collect();
        if files.is_empty() {
            return text(format!("There is nothing to stash{}.", if untracked { "" } else { " (untracked files are only stashed with includeUntracked)" }));
        }
        let mut input = labelled(&scope, json!({"action":action}));
        if let Some(m) = &message {
            input["message"] = json!(m);
        }
        input["includeUntracked"] = json!(untracked);
        ctx.ask_first(STASH, input, cards::stash_save(&target, &files, message.as_deref(), untracked)).await?;
        let mut body = Map::new();
        if let Some(m) = &message {
            body.insert("message".into(), json!(m));
        }
        body.insert("includeUntracked".into(), json!(untracked));
        let res = ctx.git_call("POST", git_route(&scope, "stash", &[]), Some(Value::Object(body))).await;
        if !res.ok {
            return route_fail("Stashing failed", &res);
        }
        let stash = res.data.as_ref().map(|d| d["stash"].clone()).filter(Value::is_object);
        return Ok(labelled(&scope, json!({
            "stashed": stash.is_some(),
            "stash": stash.map_or(Value::Null, |s| json!({"index":s["index"],"hash":s["hash"],"message":s["message"]})),
        })));
    }

    let index = match int_arg(args.get("index"), -1, 0, 10_000) {
        Some(i) if i >= 0 => i,
        _ => return text("`index` is required: the stash's index from git_status (0 is the newest)."),
    };
    let list = ctx.git_call("GET", git_route(&scope, "stashes", &[]), None).await;
    let Some(rows) = list.data.as_ref().and_then(Value::as_array).filter(|_| list.ok) else { return route_fail("PPM could not list the stashes", &list) };
    let Some(stash) = rows.iter().find(|s| s["index"].as_i64() == Some(index)) else { return text(format!("There is no stash@{{{index}}}. See git_status for the list.")) };
    ctx.ask_first(STASH, labelled(&scope, json!({"action":action,"index":index,"hash":stash["hash"]})), cards::stash_entry(&target, action, stash)).await?;
    // The hash goes with the index: the route refuses if stash@{index} is no longer this stash.
    let res = ctx.git_call("POST", git_route(&scope, &format!("stash/{action}"), &[]), Some(json!({"index":index,"hash":stash["hash"]}))).await;
    if !res.ok {
        return if res.error.as_deref().is_some_and(|e| e.to_lowercase().contains("stash list changed")) {
            Err(stale(STASH, "The stash list changed while the card waited."))
        } else {
            route_fail(&format!("Stash {action} failed"), &res)
        };
    }
    let key = match action {
        "apply" => "applied",
        "pop" => "popped",
        _ => "dropped",
    };
    let mut extra = Map::new();
    if res.data.as_ref().is_some_and(|d| d["indexRestored"] == false) {
        extra.insert("note".into(), json!("Staged changes came back unstaged: the staged part no longer applied on its own."));
    }
    let mut out = labelled(&scope, json!({}));
    out[key] = json!({"index":index,"hash":stash["hash"]});
    if let Value::Object(m) = &mut out {
        m.extend(extra);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_push_is_the_one_hard_limit_of_the_git_tools() {
        assert_eq!(PUSH_HARD_LIMIT, "a push sends commits off this machine");
    }

    #[test]
    fn head_signature_follows_the_branch_its_commit_and_its_upstream() {
        let a = json!({"branch":{"head":"main","oid":"1","upstream":"up/main","ahead":1}});
        assert_eq!(head_signature(&a), json!(["main", "1", "up/main"]));
        let moved = json!({"branch":{"head":"main","oid":"2","upstream":"up/main","ahead":1}});
        assert_ne!(head_signature(&a), head_signature(&moved));
        assert_eq!(head_signature(&json!({"branch":{"head":"main","oid":"1","upstream":"up/main","ahead":9}})), head_signature(&a), "counts are not identity");
    }
}
