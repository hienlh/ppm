//! The approval cards of the Assistant's git tools (`assistant-approval-summary-git.ts` and `…-git-history.ts`, pin `b22b8718`).
//! Built only from what the tool read back through PPM's own git routes — the files git lists, the branch it reports, the stash
//! it holds — plus the one agent-written text that will actually be used (a commit or stash message), shown verbatim in the
//! card's body. Paths, branches and the repository are exact facts: a cut copy could name a different file than the one acted
//! on. Long lists live in the body, after which a count fact lets the user check that nothing was hidden in a message made to
//! look like a list. A commit subject is repository text: cut and quoted, never the only name of the commit.
use super::card_summary::{exact_fact, fact};
use super::git_support::{NotKept, Present, PushTarget};
use serde_json::{json, Value};

/// Where a git card acts: always shown, whatever the tool.
#[derive(Clone, Debug)]
pub(crate) struct Target {
    pub project: String,
    /// Relative to the project, `.` for the project folder itself.
    pub repository: String,
    /// The branch checked out, or None on a detached HEAD.
    pub branch: Option<String>,
    /// The commit HEAD is on.
    pub oid: Option<String>,
}

pub(crate) fn short(hash: Option<&str>) -> String {
    match hash {
        Some(h) if !h.is_empty() => h.chars().take(7).collect(),
        _ => "(none)".into(),
    }
}
pub(crate) fn branch_label(t: &Target) -> String {
    match (&t.branch, &t.oid) {
        (Some(b), _) if !b.is_empty() => b.clone(),
        (_, Some(oid)) if !oid.is_empty() => format!("detached HEAD at {}", short(Some(oid))),
        _ => "no commit yet".into(),
    }
}
fn repository_label(relative: &str) -> String {
    if relative == "." { ". (the project folder)".into() } else { relative.to_owned() }
}
pub(crate) fn target_facts(t: &Target) -> Vec<Value> {
    vec![exact_fact("Project", &t.project, None), exact_fact("Repository", &repository_label(&t.repository), None), exact_fact("Branch", &branch_label(t), None)]
}
fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}
fn file_list(lines: &[String]) -> String {
    lines.join("\n")
}
fn with(mut facts: Vec<Value>, more: Vec<Value>) -> Vec<Value> {
    facts.extend(more);
    facts
}
fn body(label: &str, text: String) -> Value {
    json!({"label":label,"text":text,"format":"text"})
}

pub(crate) fn stage(t: &Target, files: &[(String, bool)], unstage: bool) -> Value {
    let n = files.len();
    let resolving = files.iter().filter(|f| f.1).count();
    let lines: Vec<String> = files.iter().map(|(p, c)| if *c { format!("{p}  (conflict — staging marks it resolved)") } else { p.clone() }).collect();
    let mut card = json!({
        "headline": if unstage { format!("Unstage {} in \"{}\" (the changes stay in the files)", plural(n, "file"), t.project) } else { format!("Stage {} in \"{}\" for the next commit", plural(n, "file"), t.project) },
        "facts": with(target_facts(t), vec![fact("Files", &n.to_string(), None)]),
        "body": body("Files", file_list(&lines)),
    });
    if resolving > 0 {
        card["warning"] = json!(format!("{} still in conflict: staging marks them resolved as they are now.", plural(resolving, "file")));
    }
    card
}

pub(crate) struct DiscardFile {
    pub path: String,
    pub untracked: bool,
    pub not_kept: Option<NotKept>,
}
fn not_kept_note(r: NotKept) -> &'static str {
    match r {
        NotKept::TooLarge => "over 20 MB — not kept, cannot be undone",
        NotKept::OverTotal => "past the 100 MB one discard keeps — not kept, cannot be undone",
        NotKept::NotAFile => "not a regular file — not kept, cannot be undone",
    }
}
const DISCARD_KEEP_WARNING: &str = "PPM keeps a copy for one day; undo with git_undo or Source Control. Staged changes are untouched.";

pub(crate) fn discard(t: &Target, files: &[DiscardFile]) -> Value {
    let lost = files.iter().filter(|f| f.not_kept.is_some()).count();
    let lines: Vec<String> = files
        .iter()
        .map(|f| {
            let mut notes = vec![];
            if f.untracked {
                notes.push("new file — deleted");
            }
            if let Some(r) = f.not_kept {
                notes.push(not_kept_note(r));
            }
            if notes.is_empty() { f.path.clone() } else { format!("{}  ({})", f.path, notes.join("; ")) }
        })
        .collect();
    let mut facts = with(target_facts(t), vec![fact("Files", &files.len().to_string(), None)]);
    if lost > 0 {
        facts.push(fact("Cannot be undone", &plural(lost, "file"), Some("warning")));
    }
    let warning = if lost == 0 {
        DISCARD_KEEP_WARNING.to_owned()
    } else if lost == files.len() {
        "PPM keeps no copy of these files: this discard cannot be undone. Staged changes are untouched.".to_owned()
    } else {
        format!("{} marked in the list cannot be undone. {}", plural(lost, "file"), DISCARD_KEEP_WARNING.replacen("a copy", "a copy of the rest", 1))
    };
    json!({
        "headline": format!("Discard the unstaged changes to {} in \"{}\"", plural(files.len(), "file"), t.project),
        "facts": facts,
        "body": body("Files", file_list(&lines)),
        "warning": warning,
    })
}

fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)).unwrap_or_default()
}

/// `record` is a discard as `GET /git/discards` lists it: `{id, kind, paths, createdAt, skipped?}`.
pub(crate) fn undo_discard(t: &Target, record: &Value) -> Value {
    let paths: Vec<String> = record["paths"].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(str::to_owned)).collect();
    let what = if record["kind"] == "hunks" { format!("the discarded blocks of {}", plural(paths.len(), "file")) } else { plural(paths.len(), "file") };
    let mut facts = with(target_facts(t), vec![exact_fact("Discard", record["id"].as_str().unwrap_or_default(), None), fact("Discarded at", &iso(record["createdAt"].as_i64().unwrap_or(0)), None)]);
    let skipped = record["skipped"].as_array().map_or(0, Vec::len);
    if skipped > 0 {
        facts.push(fact("Not kept (gone for good)", &skipped.to_string(), Some("warning")));
    }
    json!({
        "headline": format!("Undo a discard in \"{}\": write back {what}", t.project),
        "facts": facts,
        "body": body("Files written back", file_list(&paths)),
        "warning": "Each file goes back to how it was before the discard. If one has changed since, PPM writes nothing.",
    })
}

pub(crate) fn undo_commit(t: &Target, hash: &str, subject: &str) -> Value {
    json!({
        "headline": format!("Undo the last commit in \"{}\"", t.project),
        "facts": with(target_facts(t), vec![exact_fact("Commit", hash, None), fact("Subject", subject, None)]),
        "warning": "Its changes stay staged, and its message goes back to the commit box.",
    })
}

pub(crate) struct CommitFile {
    pub path: String,
    pub old_path: Option<String>,
    /// git's index letter for the file: M, A, D, R, C, T.
    pub x: String,
}
pub(crate) struct Amend {
    pub hash: String,
    pub subject: String,
    pub pushed: bool,
}

pub(crate) fn commit(t: &Target, files: &[CommitFile], message: &str, amend: Option<&Amend>, signoff: bool) -> Value {
    let n = files.len();
    let lines: Vec<String> = files.iter().map(|f| format!("{}  {}", f.x, f.old_path.as_ref().map_or_else(|| f.path.clone(), |o| format!("{o} → {}", f.path)))).collect();
    let shown = if message.trim().is_empty() { "(unchanged — the amended commit keeps its message)" } else { message };
    let mut facts = with(target_facts(t), vec![fact("Staged files", &n.to_string(), None)]);
    if let Some(a) = amend {
        facts.push(exact_fact("Replaces commit", &short(Some(&a.hash)), None));
        facts.push(fact("Its subject", &a.subject, None));
    }
    if signoff {
        facts.push(fact("Sign-off", "A Signed-off-by line is added", None));
    }
    facts.push(fact("Hooks", "The repository's commit hooks run, as when you commit in PPM.", None));
    let list = if lines.is_empty() { "(none)".to_owned() } else { file_list(&lines) };
    let mut card = json!({
        "headline": if amend.is_some() { format!("Amend the last commit in \"{}\" with {}", t.project, plural(n, "staged file")) } else { format!("Commit {} in \"{}\"", plural(n, "staged file"), t.project) },
        "facts": facts,
        // The files come first, so a message written to look like a file list cannot pass for one.
        "body": body("Commit", format!("Files ({n}):\n{list}\n\nMessage:\n{shown}")),
    });
    if amend.is_some_and(|a| a.pushed) {
        card["warning"] = json!("That commit is already on the remote: amending rewrites pushed history, and pushing it then needs a force push, which PPM never does.");
    }
    card
}

pub(crate) fn fetch(t: &Target) -> Value {
    json!({
        "headline": format!("Fetch from every remote of the repository in \"{}\"", t.project),
        "facts": target_facts(t),
        "warning": "This contacts the remotes. Nothing in your files changes; only what PPM knows about the remote branches is updated.",
    })
}

pub(crate) fn pull(t: &Target, upstream: &str, ahead: u64, behind: u64, rebase: bool) -> Value {
    json!({
        "headline": format!("Pull {upstream} into {} in \"{}\"", branch_label(t), t.project),
        "facts": with(target_facts(t), vec![
            exact_fact("Upstream", upstream, None),
            fact("Behind / ahead", &format!("{behind} behind, {ahead} ahead, as of the last fetch"), None),
            fact("How", &if rebase { format!("Rebase: your local commits ({ahead}) are replayed on top of the upstream") } else { "Merge, unless the repository is configured otherwise".to_owned() }, None),
        ]),
        "warning": "This contacts the remote and changes your files. A conflict stops the pull part way, to be resolved in PPM.",
    })
}

/// `upstream` None publishes the branch. `to` is where the push goes, exactly as git is told.
pub(crate) fn push(t: &Target, upstream: Option<&str>, to: &PushTarget, ahead: u64, behind: u64, head: Option<(&str, &str)>) -> Value {
    let publish = upstream.is_none();
    let branch = branch_label(t);
    let destination = format!("branch {} on remote {}", to.remote_branch, to.remote);
    let mut card = json!({
        "headline": if publish { format!("Publish {branch} from \"{}\" to remote {} for the first time", t.project, to.remote) } else { format!("Push {} of {branch} to {destination}", plural(ahead as usize, "commit")) },
        "facts": with(target_facts(t), vec![
            exact_fact("To", &if publish { format!("{destination}, which becomes the branch's upstream") } else { destination.clone() }, None),
            exact_fact("Refspec", &to.refspec, None),
            fact("Commits", &if publish { "the whole branch".to_owned() } else { ahead.to_string() }, None),
            fact("Force", "Never — PPM does not force push", None),
        ]),
        "warning": if behind > 0 { format!("{branch} is {} behind {}: the push will likely be refused. Pull first.", plural(behind as usize, "commit"), upstream.unwrap_or("null")) } else { "This sends your commits to the remote, where others can see them.".to_owned() },
    });
    if let Some((hash, subject)) = head {
        card["body"] = body("Newest commit pushed", format!("{hash}\n{subject}"));
    }
    card
}

/// `action` is "create" or "switch". `from` is where a new branch starts (None starts it at HEAD), `tracks` a remote branch a new
/// local one will follow.
pub(crate) fn branch(t: &Target, action: &str, name: &str, from: Option<&str>, tracks: Option<&str>, uncommitted: usize) -> Value {
    let current = branch_label(t);
    let create = action == "create";
    let mut facts = with(target_facts(t), vec![exact_fact("From", &current, None), exact_fact("To", name, None)]);
    if create {
        facts.push(exact_fact("Starts at", &from.map_or_else(|| format!("HEAD ({current})"), str::to_owned), None));
    }
    if let Some(tr) = tracks {
        facts.push(exact_fact("Follows", tr, None));
    }
    facts.push(fact("Uncommitted changes", &uncommitted.to_string(), None));
    let mut card = json!({
        "headline": if create { format!("Create the branch {name} in \"{}\" and switch to it", t.project) } else if let Some(tr) = tracks { format!("Switch to {name}, a new local branch following {tr}") } else { format!("Switch from {current} to {name}") },
        "facts": facts,
    });
    if uncommitted > 0 {
        card["warning"] = json!(format!("{} {} along; git refuses if they would be overwritten.", plural(uncommitted, "uncommitted change"), if uncommitted == 1 { "comes" } else { "come" }));
    }
    card
}

pub(crate) fn stash_save(t: &Target, files: &[String], message: Option<&str>, include_untracked: bool) -> Value {
    let n = files.len();
    let text = format!("Files ({n}):\n{}{}", file_list(files), message.map_or(String::new(), |m| format!("\n\nMessage:\n{m}")));
    json!({
        "headline": format!("Stash {} in \"{}\" and clean them from the working tree", plural(n, "changed file"), t.project),
        "facts": with(target_facts(t), vec![fact("Files", &n.to_string(), None), fact("Untracked files", if include_untracked { "Included" } else { "Left in place" }, None)]),
        "body": body("Stash", text),
        "warning": "The changes come back with git_stash apply or pop, or from Source Control.",
    })
}

/// `stash` is an entry as `GET /git/stashes` lists it: `{index, hash, message, branch, date}`.
pub(crate) fn stash_entry(t: &Target, action: &str, stash: &Value) -> Value {
    let index = stash["index"].as_i64().unwrap_or(0);
    let verb = match action {
        "apply" => "Apply",
        "pop" => "Pop",
        _ => "Drop",
    };
    let warning = match action {
        "apply" => "Its changes are written into your files; the stash stays in the list.",
        "pop" => "Its changes are written into your files and the stash leaves the list once it applies.",
        _ => "The stash is deleted and cannot be brought back from PPM.",
    };
    let mut facts = with(target_facts(t), vec![
        exact_fact("Stash", &format!("stash@{{{index}}} {}", short(stash["hash"].as_str())), None),
        fact("Message", stash["message"].as_str().unwrap_or_default(), None),
    ]);
    if let Some(b) = stash["branch"].as_str().filter(|b| !b.is_empty()) {
        facts.push(exact_fact("Made on", b, None));
    }
    facts.push(fact("Date", stash["date"].as_str().unwrap_or_default(), None));
    json!({
        "headline": format!("{verb} stash@{{{index}}} in \"{}\"", t.project),
        "facts": facts,
        "warning": warning,
    })
}

// ---- git_history and a branch's delete ----

/// The hooks fact: the ones found, or, when git could not say where hooks live, that they may run.
pub(crate) fn hooks_facts(hooks: Option<&Present>) -> Vec<Value> {
    let Some(h) = hooks else { return vec![fact("Hooks", "Could not tell where this repository keeps its git hooks; any it has will run.", Some("warning"))] };
    let mut facts = vec![];
    if !h.hooks.is_empty() {
        facts.push(exact_fact("Hooks", &format!("Runs this repository's git hooks: {} ({})", h.hooks.join(", "), h.where_), Some("warning")));
    }
    match &h.incoming {
        Some(None) => facts.push(fact("Incoming hooks", "Could not tell which git hooks the incoming commit adds; any it adds will run.", Some("warning"))),
        Some(Some(list)) if !list.is_empty() => {
            facts.push(exact_fact("Incoming hooks", &format!("Added by the incoming commit, then run: {} ({})", list.join(", "), h.where_), Some("warning")))
        }
        _ => {}
    }
    facts
}

pub(crate) enum History {
    Merge { source: String, source_tip: Option<String> },
    /// `cherry_pick` or `revert`.
    Pick { action: &'static str, hash: String, subject: String },
    Tag { name: String, hash: String, subject: String },
    /// `abort` or `continue`, with the operation as `GET /git/changes` reports it.
    Operation { action: &'static str, operation: Value },
}

fn utf16_cut(s: &str, max: usize) -> String {
    let units: Vec<u16> = s.encode_utf16().collect();
    String::from_utf16_lossy(&units[..max.min(units.len())])
}
fn quoted(subject: &str) -> String {
    let line = subject.split('\n').next().unwrap_or("");
    let n = line.encode_utf16().count();
    format!("\"{}\"", if n > 80 { format!("{}…", utf16_cut(line, 80)) } else { line.to_owned() })
}
fn operation_label(op: &Value) -> String {
    let what = op["name"].as_str().or_else(|| op["head"].as_str()).filter(|s| !s.is_empty());
    let (step, total) = (op["step"].as_u64().unwrap_or(0), op["total"].as_u64().unwrap_or(0));
    let progress = if step > 0 && total > 0 { format!(", step {step} of {total}") } else { String::new() };
    format!("{}{}{progress}", op["kind"].as_str().unwrap_or_default(), what.map_or(String::new(), |w| format!(" of {w}")))
}

pub(crate) fn history(t: &Target, card: &History, hooks: Option<&Present>) -> Value {
    let head = branch_label(t);
    let at = exact_fact("HEAD at", &short(t.oid.as_deref()), None);
    let where_ = with(target_facts(t), vec![at]);
    let hooks = hooks_facts(hooks);
    match card {
        History::Merge { source, source_tip } => json!({
            "headline": format!("Merge {source} into {head}"),
            "facts": with(where_, with(vec![
                exact_fact("Source", source, None),
                exact_fact("Source at", &short(source_tip.as_deref()), None),
                fact("Conflicts", "Conflicts stop the merge; finish or abort it with git_history", None),
            ], hooks)),
            "warning": "Your files change, and a merge commit is made unless the branch only moves forward.",
        }),
        History::Pick { action, hash, subject } => {
            let pick = *action == "cherry_pick";
            json!({
                "headline": if pick { format!("Copy commit {} {} onto {head}", short(Some(hash)), quoted(subject)) } else { format!("Add a commit undoing {} {} on {head}", short(Some(hash)), quoted(subject)) },
                "facts": with(where_, with(vec![exact_fact(if pick { "Commit copied" } else { "Commit undone" }, hash, None), fact("Its subject", subject, None)], hooks)),
                "warning": format!("Your files change and a new commit is made on {head}. A conflict stops it part way; finish or abort it with git_history."),
            })
        }
        History::Tag { name, hash, subject } => json!({
            "headline": format!("Tag {} {} as {name}", short(Some(hash)), quoted(subject)),
            "facts": with(where_, with(vec![exact_fact("Tag", name, None), exact_fact("Commit", hash, None), fact("Its subject", subject, None)], hooks)),
            "warning": "A lightweight tag, kept in this repository only: the git tools never push tags.",
        }),
        History::Operation { action, operation } => {
            let kind = operation["kind"].as_str().unwrap_or_default();
            let facts = with(where_, with(vec![fact("Operation", &operation_label(operation), None)], hooks));
            if *action == "abort" {
                json!({
                    "headline": format!("Abort the {kind} — the tree returns to before it started"),
                    "facts": facts,
                    "warning": format!("Everything the {kind} changed so far is thrown away, conflicts resolved by hand included."),
                })
            } else {
                json!({
                    "headline": format!("Continue the {kind} — creates its commit"),
                    "facts": facts,
                    "warning": "The resolved files are committed exactly as they are staged now.",
                })
            }
        }
    }
}

pub(crate) fn branch_delete(t: &Target, name: &str, commit: &str, force: bool, hooks: Option<&Present>) -> Value {
    json!({
        "headline": format!("Delete the branch {name} in \"{}\"", t.project),
        "facts": with(target_facts(t), with(vec![
            exact_fact("Deletes", name, None),
            exact_fact("Its last commit", commit, None),
            fact("Force", if force { "Yes — deleted even if it is not merged" } else { "No — git refuses if it is not merged" }, None),
        ], hooks_facts(hooks))),
        "warning": if force { "Forced: its commits not on another branch become unreachable, and git may later remove them for good." } else { "Only the branch name goes; git refuses if its commits are not merged into the current branch or its upstream." },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> Target {
        Target { project: "app".into(), repository: ".".into(), branch: Some("main".into()), oid: Some("0123456789abcdef".into()) }
    }

    #[test]
    fn every_card_names_the_project_the_repository_and_the_branch_whole() {
        let long = Target { project: "p".into(), repository: "x/".to_owned() + &"r".repeat(300), branch: None, oid: Some("abcdef0123".into()) };
        let f = target_facts(&long);
        assert_eq!(f[1]["value"].as_str().unwrap().len(), 302, "a path is never cut");
        assert_eq!(f[2]["value"], "detached HEAD at abcdef0");
        assert_eq!(branch_label(&Target { oid: None, ..long }), "no commit yet");
        assert_eq!(target_facts(&target())[1]["value"], ". (the project folder)");
    }

    #[test]
    fn stage_and_discard_cards_list_every_file_and_say_what_cannot_be_undone() {
        let c = stage(&target(), &[("a".into(), false), ("b".into(), true)], false);
        assert_eq!(c["headline"], "Stage 2 files in \"app\" for the next commit");
        assert_eq!(c["body"]["text"], "a\nb  (conflict — staging marks it resolved)");
        assert_eq!(c["warning"], "1 file still in conflict: staging marks them resolved as they are now.");
        assert_eq!(stage(&target(), &[("a".into(), false)], true)["headline"], "Unstage 1 file in \"app\" (the changes stay in the files)");
        assert!(stage(&target(), &[("a".into(), false)], true).get("warning").is_none());
        let files = [
            DiscardFile { path: "n.txt".into(), untracked: true, not_kept: None },
            DiscardFile { path: "big".into(), untracked: false, not_kept: Some(NotKept::TooLarge) },
        ];
        let d = discard(&target(), &files);
        assert_eq!(d["body"]["text"], "n.txt  (new file — deleted)\nbig  (over 20 MB — not kept, cannot be undone)");
        assert_eq!(d["facts"][4], json!({"label":"Cannot be undone","value":"1 file","tone":"warning"}));
        assert_eq!(d["warning"], "1 file marked in the list cannot be undone. PPM keeps a copy of the rest for one day; undo with git_undo or Source Control. Staged changes are untouched.");
        let all = discard(&target(), &files[1..]);
        assert_eq!(all["warning"], "PPM keeps no copy of these files: this discard cannot be undone. Staged changes are untouched.");
        assert_eq!(discard(&target(), &files[..1])["warning"], DISCARD_KEEP_WARNING);
    }

    #[test]
    fn a_commit_card_puts_the_files_before_the_message_and_flags_a_pushed_amend() {
        let files = [CommitFile { path: "b".into(), old_path: Some("a".into()), x: "R".into() }, CommitFile { path: "c".into(), old_path: None, x: "M".into() }];
        let c = commit(&target(), &files, "Fix\n\nFiles (9):\nx", None, true);
        assert_eq!(c["body"]["text"], "Files (2):\nR  a → b\nM  c\n\nMessage:\nFix\n\nFiles (9):\nx");
        assert_eq!(c["headline"], "Commit 2 staged files in \"app\"");
        assert!(c["facts"].as_array().unwrap().iter().any(|f| f["label"] == "Sign-off"));
        assert!(c.get("warning").is_none());
        let amend = Amend { hash: "0123456789".into(), subject: "old".into(), pushed: true };
        let a = commit(&target(), &files[..1], "  ", Some(&amend), false);
        assert_eq!(a["headline"], "Amend the last commit in \"app\" with 1 staged file");
        assert!(a["body"]["text"].as_str().unwrap().ends_with("Message:\n(unchanged — the amended commit keeps its message)"));
        assert!(a["warning"].as_str().unwrap().starts_with("That commit is already on the remote"));
        assert_eq!(commit(&target(), &[], "m", None, false)["body"]["text"], "Files (0):\n(none)\n\nMessage:\nm");
    }

    #[test]
    fn a_push_card_names_the_remote_the_refspec_and_that_it_is_never_forced() {
        let to = PushTarget { branch: "main".into(), remote: "up".into(), remote_branch: "release".into(), refspec: "refs/heads/main:refs/heads/release".into() };
        let c = push(&target(), Some("up/release"), &to, 2, 0, Some(("abc", "Subject")));
        assert_eq!(c["headline"], "Push 2 commits of main to branch release on remote up");
        assert_eq!(c["facts"][4], json!({"label":"Refspec","value":"refs/heads/main:refs/heads/release"}));
        assert_eq!(c["facts"][6]["value"], "Never — PPM does not force push");
        assert_eq!(c["body"]["text"], "abc\nSubject");
        assert_eq!(c["warning"], "This sends your commits to the remote, where others can see them.");
        let p = push(&target(), None, &to, 3, 0, None);
        assert_eq!(p["headline"], "Publish main from \"app\" to remote up for the first time");
        assert_eq!(p["facts"][5]["value"], "the whole branch");
        assert!(p.get("body").is_none());
        assert_eq!(push(&target(), Some("up/release"), &to, 1, 4, None)["warning"], "main is 4 commits behind up/release: the push will likely be refused. Pull first.");
        assert_eq!(push(&target(), Some("up/release"), &to, 1, 0, None)["headline"], "Push 1 commit of main to branch release on remote up");
    }

    #[test]
    fn branch_stash_and_sync_cards_say_what_comes_along() {
        let b = branch(&target(), "create", "feat", None, None, 2);
        assert_eq!(b["headline"], "Create the branch feat in \"app\" and switch to it");
        assert_eq!(b["facts"][5], json!({"label":"Starts at","value":"HEAD (main)"}));
        assert_eq!(b["warning"], "2 uncommitted changes come along; git refuses if they would be overwritten.");
        assert!(branch(&target(), "switch", "x", None, None, 0).get("warning").is_none());
        assert_eq!(branch(&target(), "switch", "x", None, Some("origin/x"), 1)["headline"], "Switch to x, a new local branch following origin/x");
        assert_eq!(branch(&target(), "switch", "x", None, None, 1)["warning"], "1 uncommitted change comes along; git refuses if they would be overwritten.");
        let s = stash_save(&target(), &["a".into(), "b".into()], Some("wip"), true);
        assert_eq!(s["body"]["text"], "Files (2):\na\nb\n\nMessage:\nwip");
        assert_eq!(s["facts"][4], json!({"label":"Untracked files","value":"Included"}));
        let entry = json!({"index":2,"hash":"0123456789abcdef","message":"m","branch":"main","date":"d"});
        let e = stash_entry(&target(), "drop", &entry);
        assert_eq!(e["headline"], "Drop stash@{2} in \"app\"");
        assert_eq!(e["facts"][3], json!({"label":"Stash","value":"stash@{2} 0123456"}));
        assert_eq!(e["warning"], "The stash is deleted and cannot be brought back from PPM.");
        assert_eq!(pull(&target(), "up/main", 1, 3, true)["facts"][5]["value"], "Rebase: your local commits (1) are replayed on top of the upstream");
        assert_eq!(fetch(&target())["headline"], "Fetch from every remote of the repository in \"app\"");
    }

    #[test]
    fn history_cards_quote_a_subject_and_disclose_hooks() {
        let present = Present { hooks: vec!["pre-commit".into()], where_: ".husky".into(), incoming: Some(Some(vec!["commit-msg".into()])) };
        let pick = History::Pick { action: "cherry_pick", hash: "abcdef0123".into(), subject: format!("{}\nsecond line", "s".repeat(100)) };
        let c = history(&target(), &pick, Some(&present));
        assert_eq!(c["headline"], format!("Copy commit abcdef0 \"{}…\" onto main", "s".repeat(80)));
        let labels: Vec<&str> = c["facts"].as_array().unwrap().iter().map(|f| f["label"].as_str().unwrap()).collect();
        assert_eq!(labels, ["Project", "Repository", "Branch", "HEAD at", "Commit copied", "Its subject", "Hooks", "Incoming hooks"]);
        assert_eq!(c["facts"][6]["value"], "Runs this repository's git hooks: pre-commit (.husky)");
        assert_eq!(c["facts"][7]["value"], "Added by the incoming commit, then run: commit-msg (.husky)");
        let unknown = hooks_facts(None);
        assert_eq!(unknown[0]["tone"], "warning");
        let nothing = Present { hooks: vec![], where_: ".git/hooks".into(), incoming: Some(None) };
        assert_eq!(hooks_facts(Some(&nothing)).len(), 1);
        assert!(hooks_facts(Some(&Present { hooks: vec![], where_: "x".into(), incoming: Some(Some(vec![])) })).is_empty());
        let merge = history(&target(), &History::Merge { source: "dev".into(), source_tip: Some("fedcba9876".into()) }, None);
        assert_eq!(merge["headline"], "Merge dev into main");
        assert_eq!(merge["facts"][5], json!({"label":"Source at","value":"fedcba9"}));
        let tag = history(&target(), &History::Tag { name: "v1".into(), hash: "abcdef0123".into(), subject: "s".into() }, None);
        assert_eq!(tag["headline"], "Tag abcdef0 \"s\" as v1");
        let op = json!({"kind":"merge","name":"dev","step":null,"total":null});
        let abort = history(&target(), &History::Operation { action: "abort", operation: op.clone() }, None);
        assert_eq!(abort["headline"], "Abort the merge — the tree returns to before it started");
        assert_eq!(abort["facts"][4], json!({"label":"Operation","value":"merge of dev"}));
        let rebase = json!({"kind":"rebase","head":"topic","step":2,"total":5});
        assert_eq!(operation_label(&rebase), "rebase of topic, step 2 of 5");
        assert_eq!(history(&target(), &History::Operation { action: "continue", operation: op }, None)["headline"], "Continue the merge — creates its commit");
    }

    #[test]
    fn a_branch_delete_card_names_the_commit_that_brings_it_back() {
        let c = branch_delete(&target(), "old", "abcdef0123456789", true, None);
        assert_eq!(c["headline"], "Delete the branch old in \"app\"");
        assert_eq!(c["facts"][4], json!({"label":"Its last commit","value":"abcdef0123456789"}));
        assert_eq!(c["facts"][5], json!({"label":"Force","value":"Yes — deleted even if it is not merged"}));
        assert!(c["warning"].as_str().unwrap().starts_with("Forced:"));
        assert!(branch_delete(&target(), "old", "a", false, None)["warning"].as_str().unwrap().starts_with("Only the branch name goes"));
    }

    #[test]
    fn an_undone_discard_card_lists_what_is_written_back() {
        let rec = json!({"id":"abc","kind":"hunks","paths":["f"],"createdAt":1_700_000_000_123i64,"skipped":["g"]});
        let c = undo_discard(&target(), &rec);
        assert_eq!(c["headline"], "Undo a discard in \"app\": write back the discarded blocks of 1 file");
        assert_eq!(c["facts"][4], json!({"label":"Discarded at","value":"2023-11-14T22:13:20.123Z"}));
        assert_eq!(c["facts"][5], json!({"label":"Not kept (gone for good)","value":"1","tone":"warning"}));
        let files = undo_discard(&target(), &json!({"id":"x","kind":"files","paths":["a","b"],"createdAt":0}));
        assert_eq!(files["headline"], "Undo a discard in \"app\": write back 2 files");
        assert_eq!(undo_commit(&target(), "abc", "s")["facts"][4], json!({"label":"Subject","value":"s"}));
    }
}
