//! `git_history`: merge, cherry-pick, revert, tag, and aborting or continuing an operation that stopped part way
//! (`assistant-git-history-tool.ts`, `assistant-git-history-plan.ts`, pin `b22b8718`). One card per call, built from what PPM's
//! routes answered; after the user answers, HEAD's branch and commit and the operation under way must be what the card showed (and
//! a merge's source still at the commit it showed), or nothing runs. Exactly one write route is called. A merge, pick or revert
//! that stops on a conflict is not a failure to hide: the answer lists the conflicted files and says how to finish or abort.
use super::family::{text, Ctx};
use super::git_cards::{self as cards, History};
use super::git_support::{hooks_in_commits, hooks_present, Present};
use super::git_tools::{card_target, git_route, labelled, ref_arg, route_error, route_fail, stale, Scope, HISTORY};
use super::settings_write::{Answer, Refusal};
use serde_json::{json, Map, Value};
use std::path::Path;

const ACTIONS: [&str; 6] = ["merge", "cherry_pick", "revert", "tag", "abort", "continue"];
/// How far back a commit named by hash is looked for, across every branch.
const HISTORY_LOOKUP: u32 = 1000;
const MAX_LISTED_CONFLICTS: usize = 50;

fn route_of(action: &str) -> &'static str {
    match action {
        "merge" => "merge",
        "cherry_pick" => "cherry-pick",
        "revert" => "revert",
        "tag" => "tag",
        "abort" => "operation/abort",
        _ => "operation/continue",
    }
}

/// The arguments each action takes; any other one is refused rather than ignored.
fn action_args(action: &str) -> &'static [&'static str] {
    match action {
        "merge" => &["source"],
        "cherry_pick" | "revert" => &["hash"],
        "tag" => &["name", "at"],
        _ => &[],
    }
}
const OPTIONAL_ARGS: [&str; 4] = ["source", "hash", "name", "at"];

/// The hooks each action can run, generously: a hook listed here that git skips costs a line on the card, one left out would
/// hide code that runs. Every ref update can run `reference-transaction`.
const COMMITTING: [&str; 4] = ["pre-commit", "prepare-commit-msg", "commit-msg", "post-commit"];
fn hooks_of(action: &str) -> Vec<&'static str> {
    let mut v: Vec<&'static str> = match action {
        "merge" => vec!["pre-merge-commit", "prepare-commit-msg", "commit-msg", "post-merge"],
        "cherry_pick" | "revert" => COMMITTING.to_vec(),
        "tag" => vec![],
        "abort" => vec!["post-checkout"],
        _ => [COMMITTING.to_vec(), vec!["post-merge", "post-rewrite", "post-checkout"]].concat(),
    };
    v.push("reference-transaction");
    v
}

struct Plan {
    card: History,
    /// The write route's body, built from what was looked up.
    body: Value,
    /// For a merge: the source branch's tip the card showed, checked again after the answer.
    source_tip: Option<String>,
}

fn signature(c: &Value) -> Value {
    json!([c["branch"]["head"], c["branch"]["oid"], c["operation"]])
}

/// What the repository looks like after the write, with the files left in conflict.
fn state_of(changes: &Value) -> Map<String, Value> {
    let conflicts: Vec<&str> = changes["files"].as_array().into_iter().flatten().filter(|f| f["conflict"] == true).filter_map(|f| f["path"].as_str()).collect();
    let mut m = Map::new();
    m.insert("branch".into(), json!({"name":changes["branch"]["head"],"commit":changes["branch"]["oid"]}));
    m.insert("operation".into(), changes["operation"].clone());
    if !conflicts.is_empty() {
        m.insert("conflictCount".into(), json!(conflicts.len()));
        m.insert("conflicts".into(), json!(conflicts.iter().take(MAX_LISTED_CONFLICTS).collect::<Vec<_>>()));
    }
    m
}

/// The refusals every action shares, read off the repository's state.
fn state_problem(action: &str, changes: &Value) -> Option<String> {
    let files = changes["files"].as_array().map_or(&[][..], Vec::as_slice);
    let op = &changes["operation"];
    let conflicts = files.iter().filter(|f| f["conflict"] == true).count();
    if action == "abort" || action == "continue" {
        if !op.is_object() {
            return Some(format!("There is no merge, rebase, cherry-pick or revert under way to {action}."));
        }
        if action == "continue" && conflicts > 0 {
            return Some(format!("{conflicts} file(s) are still in conflict: resolve them and stage them with git_stage first."));
        }
        return None;
    }
    if op.is_object() {
        return Some(format!("A {} is under way; finish it with git_history continue, or abort it, first.", op["kind"].as_str().unwrap_or_default()));
    }
    if conflicts > 0 {
        return Some(format!("{conflicts} file(s) are in conflict; resolve them first."));
    }
    if changes["branch"]["oid"].is_null() {
        return Some("This repository has no commit yet.".into());
    }
    if action == "tag" {
        return None;
    }
    if changes["branch"]["head"].is_null() {
        return Some("HEAD is detached; switch to a branch first (git_branch).".into());
    }
    if files.iter().any(|f| f["untracked"] != true && (f["staged"].is_object() || f["unstaged"].is_object())) {
        return Some("There are uncommitted changes to tracked files: commit or stash them first.".into());
    }
    None
}

/// A local branch by name, or a remote one as `origin/x`; never a remote's HEAD alias.
fn merge_source<'a>(refs: &'a [Value], name: &str) -> Option<&'a Value> {
    refs.iter().find(|r| (r["type"] == "branch" || (r["type"] == "remote" && !r["name"].as_str().unwrap_or_default().ends_with("/HEAD"))) && r["name"] == name)
}

async fn read_refs(ctx: &Ctx<'_>, scope: &Scope) -> Result<Vec<Value>, Refusal> {
    let res = ctx.git_call("GET", git_route(scope, "refs", &[]), None).await;
    match res.data.as_ref().and_then(Value::as_array).filter(|_| res.ok) {
        Some(list) => Ok(list.clone()),
        None => route_fail("PPM could not list the branches and tags", &res),
    }
}

fn is_hash(v: &str) -> bool {
    (7..=64).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A commit by full or abbreviated hash, as the history lists it; one match only.
async fn find_commit(ctx: &Ctx<'_>, scope: &Scope, value: Option<&Value>, label: &str) -> Result<Value, Refusal> {
    let Some(want) = value.and_then(Value::as_str).filter(|v| is_hash(v)) else {
        return text(format!("`{label}` must be a commit id: 7 to 64 hexadecimal characters, as git_log gives it."));
    };
    let res = ctx.git_call("GET", git_route(scope, "graph", &[("max", HISTORY_LOOKUP.to_string())]), None).await;
    let Some(data) = res.data.as_ref().filter(|_| res.ok) else { return route_fail("PPM could not read the history", &res) };
    let want_lower = want.to_lowercase();
    let matches: Vec<&Value> = data["commits"].as_array().into_iter().flatten().filter(|c| c["hash"].as_str().unwrap_or_default().to_lowercase().starts_with(&want_lower)).collect();
    match matches.len() {
        0 => text(format!("No commit {want} among the newest {HISTORY_LOOKUP} commits of any branch. Check it with git_log.")),
        1 => Ok(matches[0].clone()),
        n => text(format!("{want} names {n} commits; give more of the hash.")),
    }
}

async fn plan(ctx: &Ctx<'_>, scope: &Scope, action: &str, args: &Value, changes: &Value) -> Result<Plan, Refusal> {
    if let Some(problem) = state_problem(action, changes) {
        return text(problem);
    }
    let branch = &changes["branch"];
    let operation = &changes["operation"];

    if action == "abort" || action == "continue" {
        let act = if action == "abort" { "abort" } else { "continue" };
        return Ok(Plan { card: History::Operation { action: act, operation: operation.clone() }, body: json!({}), source_tip: None });
    }

    if action == "merge" {
        let source = ref_arg(args.get("source"), "source").or_else(|e| text(e))?;
        if branch["head"] == source.as_str() {
            return text(format!("{source} is the branch checked out; it cannot be merged into itself."));
        }
        let refs = read_refs(ctx, scope).await?;
        let Some(found) = merge_source(&refs, &source) else {
            return text(format!("There is no branch named {source}, locally or as a remote branch like origin/{source}. See git_branches."));
        };
        // Merged by its full ref: by short name, git would take a tag spelled the same before the branch.
        let full = format!("{}/{}", if found["type"] == "branch" { "refs/heads" } else { "refs/remotes" }, found["name"].as_str().unwrap_or_default());
        let tip = found["hash"].as_str().unwrap_or_default().to_owned();
        return Ok(Plan { card: History::Merge { source: found["name"].as_str().unwrap_or_default().to_owned(), source_tip: Some(tip.clone()) }, body: json!({"source":full}), source_tip: Some(tip) });
    }

    if action == "cherry_pick" || action == "revert" {
        let commit = find_commit(ctx, scope, args.get("hash"), "hash").await?;
        let hash = commit["hash"].as_str().unwrap_or_default().to_owned();
        if commit["parents"].as_array().is_some_and(|p| p.len() > 1) {
            return text(format!("{} is a merge commit; picking or reverting one is not supported here.", hash.chars().take(7).collect::<String>()));
        }
        let act = if action == "revert" { "revert" } else { "cherry_pick" };
        return Ok(Plan { card: History::Pick { action: act, hash: hash.clone(), subject: commit["subject"].as_str().unwrap_or_default().to_owned() }, body: json!({"hash":hash}), source_tip: None });
    }

    // Tag.
    let name = ref_arg(args.get("name"), "name").or_else(|e| text(e))?;
    let refs = read_refs(ctx, scope).await?;
    if refs.iter().any(|r| r["type"] == "tag" && r["name"] == name.as_str()) {
        return text(format!("A tag named {name} already exists."));
    }
    let last = &changes["lastCommit"];
    let oid = branch["oid"].as_str().unwrap_or_default().to_owned();
    let mut commit = (oid.clone(), if last["hash"] == oid.as_str() { last["subject"].as_str().unwrap_or_default().to_owned() } else { String::new() });
    if args.get("at").is_some_and(|a| !a.is_null()) {
        let found = find_commit(ctx, scope, args.get("at"), "at").await?;
        commit = (found["hash"].as_str().unwrap_or_default().to_owned(), found["subject"].as_str().unwrap_or_default().to_owned());
    }
    Ok(Plan { body: json!({"name":name,"hash":commit.0}), card: History::Tag { name, hash: commit.0, subject: commit.1 }, source_tip: None })
}

/// The commits whose tree git writes before it runs the hooks: a merge's source tip, a picked commit, and for a revert both the
/// commit and its parent (a revert brings back what the commit removed, from the parent's tree).
fn incoming_commits(plan: &Plan) -> Vec<String> {
    match &plan.card {
        History::Merge { .. } => plan.source_tip.iter().cloned().collect(),
        History::Pick { action: "cherry_pick", hash, .. } => vec![hash.clone()],
        History::Pick { hash, .. } => vec![hash.clone(), format!("{hash}^")],
        _ => vec![],
    }
}

/// The hooks present now, plus those the incoming commit adds to a tracked hooks folder.
async fn hooks_with_incoming(repo: &Path, action: &str, plan: &Plan) -> Option<Present> {
    let names = hooks_of(action);
    let hooks = hooks_present(repo, &names).await?;
    let commits = incoming_commits(plan);
    if commits.is_empty() {
        return Some(hooks);
    }
    let in_commits = hooks_in_commits(repo, &commits, &names, &hooks.where_).await;
    let incoming = in_commits.map(|list| list.into_iter().filter(|n| !hooks.hooks.contains(n)).collect::<Vec<_>>());
    Some(Present { incoming: Some(incoming), ..hooks })
}

async fn source_moved(ctx: &Ctx<'_>, scope: &Scope, source: &str, tip: &str) -> bool {
    let res = ctx.git_call("GET", git_route(scope, "refs", &[]), None).await;
    let Some(refs) = res.data.as_ref().and_then(Value::as_array).filter(|_| res.ok) else { return true };
    merge_source(refs, source).and_then(|r| r["hash"].as_str()) != Some(tip)
}

pub(crate) async fn history(ctx: &Ctx<'_>, args: &Value) -> Answer {
    let Some(action) = args.get("action").and_then(Value::as_str).filter(|a| ACTIONS.contains(a)) else {
        return text("`action` must be \"merge\", \"cherry_pick\", \"revert\", \"tag\", \"abort\" or \"continue\".");
    };
    if let Some(stray) = OPTIONAL_ARGS.iter().find(|k| args.get(**k).is_some_and(|v| !v.is_null()) && !action_args(action).contains(k)) {
        return text(format!("`{stray}` does not apply to {action}."));
    }
    let scope = ctx.scope_or_refuse(args).await?;
    let changes = ctx.read_changes(&scope).await?;
    let plan = plan(ctx, &scope, action, args, &changes).await?;

    let hooks = hooks_with_incoming(Path::new(&scope.path), action, &plan).await;
    let mut input = labelled(&scope, json!({"action":action}));
    if let (Value::Object(m), Value::Object(b)) = (&mut input, &plan.body) {
        m.extend(b.clone());
    }
    ctx.ask_first(HISTORY, input, cards::history(&card_target(&scope, &changes), &plan.card, hooks.as_ref())).await?;

    // The user approved this change on this commit: anything that moved since would make it another.
    let again = ctx.read_changes(&scope).await?;
    if signature(&again) != signature(&changes) {
        return Err(stale(HISTORY, "The branch, the commit HEAD is on, or the operation under way changed while the card waited."));
    }
    if let (History::Merge { source, .. }, Some(tip)) = (&plan.card, &plan.source_tip) {
        if source_moved(ctx, &scope, source, tip).await {
            return Err(stale(HISTORY, &format!("{source} moved to another commit while the card waited.")));
        }
    }

    let res = ctx.git_call("POST", git_route(&scope, route_of(action), &[]), Some(plan.body.clone())).await;
    let after = ctx.read_changes(&scope).await;
    let state = after.as_ref().map(state_of).unwrap_or_default();
    if !res.ok {
        // A merge, pick, revert or continue that stopped on a conflict has still changed the tree.
        if action != "abort" && after.as_ref().is_ok_and(|c| c["operation"].is_object()) {
            let mut out = labelled(&scope, json!({"action":action,"stopped":true,"reason":super::git_support::hide_remote_urls(&res.error.clone().unwrap_or_else(|| format!("PPM answered {}", res.status)))}));
            if let Value::Object(m) = &mut out {
                m.extend(state);
                m.insert("next".into(), json!("Resolve the conflicted files and stage them with git_stage, then call git_history with action continue; or abort to go back to before it started."));
            }
            return Ok(out);
        }
        return text(format!("{}\nNow: {}", route_error(&format!("The {} failed", action.replace('_', "-")), &res), Value::Object(state)));
    }
    // A merge's source is answered as the card named it, not as the full ref sent to git.
    let mut out = labelled(&scope, json!({"action":action,"done":true}));
    if let Value::Object(m) = &mut out {
        if let Value::Object(b) = &plan.body {
            m.extend(b.clone());
        }
        if let History::Merge { source, .. } = &plan.card {
            m.insert("source".into(), json!(source));
        }
        m.extend(state);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean() -> Value {
        json!({"branch":{"head":"main","oid":"abc","upstream":null},"operation":null,"files":[]})
    }

    #[test]
    fn every_action_has_its_write_route_and_the_arguments_it_takes() {
        assert_eq!(ACTIONS.map(route_of), ["merge", "cherry-pick", "revert", "tag", "operation/abort", "operation/continue"]);
        assert_eq!(action_args("tag"), ["name", "at"]);
        assert!(action_args("abort").is_empty());
        for a in ACTIONS {
            assert!(hooks_of(a).contains(&"reference-transaction"), "{a}");
        }
        assert!(hooks_of("merge").contains(&"pre-merge-commit"));
    }

    #[test]
    fn the_repository_state_decides_what_may_be_asked() {
        assert_eq!(state_problem("merge", &clean()), None);
        let op = json!({"branch":{"head":"main","oid":"abc"},"operation":{"kind":"merge"},"files":[]});
        assert_eq!(state_problem("merge", &op).unwrap(), "A merge is under way; finish it with git_history continue, or abort it, first.");
        assert_eq!(state_problem("abort", &op), None);
        assert_eq!(state_problem("abort", &clean()).unwrap(), "There is no merge, rebase, cherry-pick or revert under way to abort.");
        let conflicted = json!({"branch":{"head":"main","oid":"abc"},"operation":{"kind":"merge"},"files":[{"path":"a","conflict":true}]});
        assert_eq!(state_problem("continue", &conflicted).unwrap(), "1 file(s) are still in conflict: resolve them and stage them with git_stage first.");
        let dirty = json!({"branch":{"head":"main","oid":"abc"},"operation":null,"files":[{"path":"a","untracked":false,"conflict":false,"unstaged":{"added":1,"removed":0},"staged":null}]});
        assert_eq!(state_problem("revert", &dirty).unwrap(), "There are uncommitted changes to tracked files: commit or stash them first.");
        assert_eq!(state_problem("tag", &dirty), None, "a tag changes no file");
        let untracked = json!({"branch":{"head":"main","oid":"abc"},"operation":null,"files":[{"path":"u","untracked":true,"conflict":false,"unstaged":null,"staged":null}]});
        assert_eq!(state_problem("merge", &untracked), None, "an untracked file does not block");
        let detached = json!({"branch":{"head":null,"oid":"abc"},"operation":null,"files":[]});
        assert_eq!(state_problem("cherry_pick", &detached).unwrap(), "HEAD is detached; switch to a branch first (git_branch).");
        assert_eq!(state_problem("tag", &detached), None);
        let empty = json!({"branch":{"head":"main","oid":null},"operation":null,"files":[]});
        assert_eq!(state_problem("tag", &empty).unwrap(), "This repository has no commit yet.");
    }

    #[test]
    fn a_merge_source_is_a_branch_or_a_remote_branch_never_a_tag_or_a_remote_head() {
        let refs = vec![
            json!({"type":"branch","name":"dev","hash":"1"}),
            json!({"type":"remote","name":"origin/dev","hash":"2"}),
            json!({"type":"remote","name":"origin/HEAD","hash":"3"}),
            json!({"type":"tag","name":"v1","hash":"4"}),
        ];
        assert_eq!(merge_source(&refs, "dev").unwrap()["hash"], "1");
        assert_eq!(merge_source(&refs, "origin/dev").unwrap()["hash"], "2");
        assert!(merge_source(&refs, "origin/HEAD").is_none());
        assert!(merge_source(&refs, "v1").is_none());
    }

    #[test]
    fn state_after_a_write_lists_at_most_fifty_conflicts() {
        let files: Vec<Value> = (0..60).map(|i| json!({"path":format!("f{i}"),"conflict":true})).collect();
        let s = state_of(&json!({"branch":{"head":"main","oid":"abc"},"operation":{"kind":"merge"},"files":files}));
        assert_eq!(s["conflictCount"], 60);
        assert_eq!(s["conflicts"].as_array().unwrap().len(), 50);
        assert!(state_of(&clean()).get("conflicts").is_none());
    }

    #[test]
    fn a_revert_reads_both_the_commit_and_its_parent_for_incoming_hooks() {
        let revert = Plan { card: History::Pick { action: "revert", hash: "abc".into(), subject: String::new() }, body: json!({}), source_tip: None };
        assert_eq!(incoming_commits(&revert), ["abc", "abc^"]);
        let pick = Plan { card: History::Pick { action: "cherry_pick", hash: "abc".into(), subject: String::new() }, body: json!({}), source_tip: None };
        assert_eq!(incoming_commits(&pick), ["abc"]);
        let merge = Plan { card: History::Merge { source: "dev".into(), source_tip: Some("t".into()) }, body: json!({}), source_tip: Some("t".into()) };
        assert_eq!(incoming_commits(&merge), ["t"]);
        let tag = Plan { card: History::Tag { name: "v".into(), hash: "h".into(), subject: String::new() }, body: json!({}), source_tip: None };
        assert!(incoming_commits(&tag).is_empty());
    }

    #[test]
    fn a_commit_id_is_hex_of_seven_to_sixty_four_digits() {
        assert!(is_hash("abcdef0") && is_hash("ABCDEF0123"));
        assert!(!is_hash("abcdef") && !is_hash("xyzxyzxyz") && !is_hash(&"a".repeat(65)));
    }
}
