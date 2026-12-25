//! Shell commands a paper may stand for, each locked to the very command the user read on the card:
//! - a message sent out (`kind: "message"`): a command PPM's hard limits read as sending a message (Slack, Telegram,
//!   mail APIs…) or a GitHub comment or review, which sends the text of one draft file. The paper locks the command
//!   (who gets it, and where, are in it) and the sha256 of that file; the file is hashed again when the paper is used.
//! - a pull request merged once CI is green (`kind: "merge"`): `gh pr merge <N> --repo <owner/name>` with a few safe
//!   flags, locked to that repo and PR and to the base and head branches GitHub named when the user signed.
//!
//! What PPM's floor holds back comes first ([`on_the_spot`]): its own word list, then the Smart hard limits.
use super::target::{OnTheSpot, Target};
use crate::smart_approval::{
    hard_limit_shell::shell_hard_limits,
    shell_groups::{MARK_CLOSE, MARK_OPEN_INLINE, MARK_OPEN_SUBSHELL, MARK_TOO_DEEP, MARK_UNREADABLE},
    shell_words::{split_commands_raw, Dialect},
    types::{is_secret_path, HardLimitCategory},
};
use serde_json::{json, Value};

/// The tool name a locked shell target carries, whichever provider runs the command.
pub(crate) const SHELL: &str = "shell";
const MAX_COMMAND: usize = 4_000;

/// Claude's shell tools, and the names PPM gives a Codex command.
pub(crate) fn is_shell_tool(bare: &str) -> bool {
    matches!(bare, "Bash" | "PowerShell")
}

fn dialect(powershell: bool) -> Dialect {
    if powershell {
        Dialect::PowerShell
    } else {
        Dialect::Bash
    }
}

/// The one command line `command` is, as written, or None when it chains, groups or hides anything.
fn single_command(command: &str, powershell: bool) -> Option<Vec<String>> {
    let mut all = split_commands_raw(command, dialect(powershell));
    if all.len() != 1 {
        return None;
    }
    let words = all.pop()?;
    let marker = |w: &String| [MARK_OPEN_SUBSHELL, MARK_OPEN_INLINE, MARK_CLOSE, MARK_TOO_DEEP, MARK_UNREADABLE].contains(&w.as_str());
    (!words.is_empty() && !words.iter().any(marker)).then_some(words)
}

/// What PPM holds back for the user to sign on the spot: its own word list first (it names a release as a release),
/// then the Smart hard limits' production, delete, secret and permission kinds. A message or spending is not on the
/// spot: a paper may lock a message, and spending is simply not signable here.
pub(crate) fn on_the_spot(command: &str, powershell: bool) -> Option<OnTheSpot> {
    if let Some(kind) = super::target::shell_on_the_spot(command) {
        return Some(kind);
    }
    shell_hard_limits(command, None, None, powershell).iter().find_map(|hit| match hit.category {
        HardLimitCategory::Production => Some(OnTheSpot::DeployProduction),
        HardLimitCategory::Destructive => Some(OnTheSpot::RealDataDelete),
        HardLimitCategory::Secrets => Some(OnTheSpot::Vault),
        HardLimitCategory::Permissions => Some(OnTheSpot::WidenPermissions),
        HardLimitCategory::Message | HardLimitCategory::Money => None,
    })
}

/// A `gh pr merge` a paper may stand for.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Merge {
    pub repo: String,
    pub pr: u64,
    /// The commit `--match-head-commit` pins, when the command names one.
    pub commit: Option<String>,
}

fn repo_shaped(r: &str) -> bool {
    let mut parts = r.split('/');
    let ok = |p: Option<&str>| p.is_some_and(|p| !p.is_empty() && p.len() <= 100 && p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) && p != "." && p != "..");
    ok(parts.next()) && ok(parts.next()) && parts.next().is_none()
}

fn sha_shaped(s: &str) -> bool {
    (7..=40).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `gh pr merge <N> --repo <owner/name>` with only these flags: `--squash`, `--merge`, `--rebase`, `--delete-branch`
/// (and their one-letter forms), `--subject`/`--body` text and `--match-head-commit <sha>`. `--admin` (past branch
/// protection), `--auto` (merges later, whatever CI says then) and anything else are not a merge a paper stands for.
pub(crate) fn parse_merge(command: &str, powershell: bool) -> Option<Merge> {
    let words = single_command(command, powershell)?;
    if words.len() < 4 || words[0] != "gh" || words[1] != "pr" || words[2] != "merge" {
        return None;
    }
    let (mut repo, mut pr, mut commit) = (None, None, None);
    let mut i = 3;
    while i < words.len() {
        let w = words[i].as_str();
        let (flag, inline) = match w.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_owned())),
            _ => (w, None),
        };
        let mut value = || -> Option<String> {
            match inline.clone() {
                Some(v) => Some(v),
                None => {
                    i += 1;
                    words.get(i).cloned()
                }
            }
        };
        match flag {
            "--repo" | "-R" => repo = Some(value()?),
            "--match-head-commit" => commit = Some(value()?),
            "--subject" | "-t" | "--body" | "-b" => {
                value()?;
            }
            "--squash" | "-s" | "--merge" | "-m" | "--rebase" | "-r" | "--delete-branch" | "-d" if inline.is_none() => {}
            n if !n.starts_with('-') && pr.is_none() => pr = Some(n.parse::<u64>().ok().filter(|n| (1..=99_999_999).contains(n))?),
            _ => return None,
        }
        i += 1;
    }
    let repo = repo.filter(|r| repo_shaped(r))?;
    if commit.as_deref().is_some_and(|c| !sha_shaped(c)) {
        return None;
    }
    Some(Merge { repo, pr: pr?, commit })
}

/// Whether the command sends a message, as PPM reads it: a Smart "message" hard limit and no other kind, or a
/// `gh pr comment|review` / `gh issue comment` that does nothing else.
pub(crate) fn sends_message(command: &str, powershell: bool) -> Result<(), String> {
    let hits = shell_hard_limits(command, None, None, powershell);
    if let Some(other) = hits.iter().find(|h| h.category != HardLimitCategory::Message) {
        return Err(format!("it does more than send a message ({})", other.reason));
    }
    if !hits.is_empty() {
        return Ok(());
    }
    let github = single_command(command, powershell).is_some_and(|w| {
        w.len() >= 3 && w[0] == "gh" && ((w[1] == "pr" && matches!(w[2].as_str(), "comment" | "review")) || (w[1] == "issue" && w[2] == "comment"))
    });
    if github {
        Ok(())
    } else {
        Err("PPM does not read this command as sending a message".into())
    }
}

/// The target of a real shell call: a merge when it is one, else a message when it sends one, else none.
pub(crate) fn of_call(bare: &str, input: &Value) -> Option<Target> {
    let command = input["command"].as_str().map(str::trim).filter(|c| !c.is_empty() && c.len() <= MAX_COMMAND)?;
    let powershell = bare == "PowerShell";
    let shell = if powershell { "powershell" } else { "bash" };
    if let Some(m) = parse_merge(command, powershell) {
        let locked = json!({"tool": SHELL, "shell": shell, "kind": "merge", "command": command, "repo": m.repo, "pr": m.pr});
        return Some(Target { kind: "merge", locked, label: format!("Merge PR #{} in {}", m.pr, m.repo) });
    }
    sends_message(command, powershell).ok()?;
    Some(Target { kind: "message", locked: json!({"tool": SHELL, "shell": shell, "kind": "message", "command": command}), label: "Send a message".into() })
}

fn branch_shaped(b: &str) -> bool {
    !b.is_empty() && b.len() <= 250 && !b.contains("..") && b.bytes().all(|c| c.is_ascii_graphic() && !matches!(c, b'~' | b'^' | b':' | b'\\' | b'?' | b'*' | b'['))
}

fn short(command: &str) -> String {
    let one: String = command.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > 120 {
        format!("{}…", one.chars().take(119).collect::<String>())
    } else {
        one
    }
}

/// The target a paper locks for a shell command. `args`: `command`, `shell` (`bash`, the default, or `powershell`;
/// the tool name decides it when it is `Bash` or `PowerShell`), and for a message `draft: {path, sha256}`, for a
/// merge `base` and `head` (the branches GitHub named when the user signed).
pub(crate) fn for_paper(bare: &str, args: &Value) -> Result<Target, String> {
    let command = args["command"].as_str().map(str::trim).filter(|c| !c.is_empty()).ok_or("`command` is required: the exact command the paper allows.")?;
    if command.len() > MAX_COMMAND {
        return Err(format!("The command is longer than {MAX_COMMAND} characters; put the text in a draft file."));
    }
    let powershell = match bare {
        "PowerShell" => true,
        "Bash" => false,
        _ => match args["shell"].as_str() {
            None | Some("bash") => false,
            Some("powershell") => true,
            Some(_) => return Err("`shell` must be bash or powershell.".into()),
        },
    };
    if let Some(kind) = on_the_spot(command, powershell) {
        return Err(format!("No paper may allow {}: the user signs that only when it happens.", kind.label()));
    }
    let shell = if powershell { "powershell" } else { "bash" };
    if let Some(m) = parse_merge(command, powershell) {
        let base = super::target::text(args, "base").filter(|b| branch_shaped(b)).ok_or("The merge's base branch is missing: PPM reads it from GitHub when the paper is proposed.")?;
        let head = super::target::text(args, "head").filter(|b| branch_shaped(b)).ok_or("The merge's head branch is missing: PPM reads it from GitHub when the paper is proposed.")?;
        let pinned = m.commit.as_deref().map(|c| format!(", commit {}", &c[..c.len().min(12)])).unwrap_or_default();
        // The signer's own "this PR touches money or rules": then it needs a blind check whatever the project declares.
        let blind = args["blindCheck"] == true;
        let checked = if blind { ", after a blind check" } else { "" };
        return Ok(Target {
            kind: "merge",
            locked: json!({"tool": SHELL, "shell": shell, "kind": "merge", "command": command, "repo": m.repo, "pr": m.pr, "base": base, "head": head, "blindCheck": blind}),
            label: format!("Merge PR #{} in {} ({head} into {base}{pinned}) once CI is green{checked}", m.pr, m.repo),
        });
    }
    if command.split_whitespace().take(3).collect::<Vec<_>>() == ["gh", "pr", "merge"] {
        return Err("A merge paper allows only `gh pr merge <N> --repo <owner/name>` with --squash, --merge, --rebase, --delete-branch, --subject, --body or --match-head-commit; never --admin or --auto.".into());
    }
    sends_message(command, powershell).map_err(|why| format!("Not a message a paper may lock: {why}."))?;
    let draft = &args["draft"];
    let path = draft["path"].as_str().map(str::trim).filter(|p| !p.is_empty()).ok_or("`draftFile` is required: a message paper locks the text of one draft file the command sends.")?;
    let sha = draft["sha256"].as_str().filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit())).ok_or("The draft file's sha256 is missing.")?;
    if is_secret_path(path) {
        return Err("The draft file is in a place that holds secrets.".into());
    }
    if !command.contains(path) {
        return Err("The command does not name the draft file, so the paper could not tell what it sends.".into());
    }
    let name = std::path::Path::new(path).file_name().and_then(|n| n.to_str()).unwrap_or(path);
    Ok(Target {
        kind: "message",
        locked: json!({"tool": SHELL, "shell": shell, "kind": "message", "command": command, "draft": {"path": path, "sha256": sha.to_ascii_lowercase()}}),
        label: format!("Send {name} (sha256 {}) with: {}", &sha[..12], short(command)),
    })
}

#[cfg(test)]
#[path = "target_shell_tests.rs"]
mod tests;
