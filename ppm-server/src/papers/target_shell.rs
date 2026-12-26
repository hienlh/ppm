//! Shell commands a paper may stand for, each locked to the very command the user read on the card:
//! - a message sent out (`kind: "message"`): one fixed sender reading one draft file, nothing else: `gh pr comment`,
//!   `gh issue comment` or `gh pr review --comment` with `--body-file`, or `curl -q` posting `@<file>` to a messaging
//!   service's message address. No interpreter and no script: what runs is all on the card. The paper locks the command
//!   (who gets it, and where, are in it) and the sha256 of that file; the file is hashed again when the paper is used.
//! - a pull request merged once CI is green (`kind: "merge"`): `gh pr merge <N> --repo <owner/name>` with a few safe
//!   flags and no free text, locked to that repo and PR and to the base and head branches GitHub named when the user
//!   signed. A merge into `main`, `master`, `prod`, `production`, `release` or `live` is signed on the spot, as a push
//!   there is.
//!
//! Both are one plain command line of a few ASCII characters ([`plain_command`]), so PPM and the shell read the same
//! words and nothing can ride after the signed ones (or after the commit PPM pins to a merge).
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
/// Branches a merge into is signed on the spot (the Smart hard limits' release branches).
pub(crate) const PROTECTED_BRANCHES: [&str; 6] = ["main", "master", "prod", "production", "release", "live"];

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

/// Whether `command` is one plain command line, read the same by PPM and by the shell: only ASCII letters and digits,
/// the space, and `-_./:=+'` (bash also `@` and `"`; PowerShell also `\`, its path separator). Everything else is
/// refused rather than understood: separators, redirection, substitution, globs, `~`, line breaks, tabs, any other
/// blank or dash or quote a shell may read differently from PPM, PowerShell's `,`, `%` (`--%`), `@` and `"`.
pub(crate) fn plain_command(command: &str, powershell: bool) -> bool {
    let allowed = |c: char| {
        c.is_ascii_alphanumeric()
            || matches!(c, ' ' | '-' | '_' | '.' | '/' | ':' | '=' | '+' | '\'')
            || (!powershell && matches!(c, '@' | '"'))
            || (powershell && c == '\\')
    };
    !command.is_empty() && command.len() <= MAX_COMMAND && command.chars().all(allowed)
}

/// The one command line `command` is, as written, or None when it is not plain, splits into more than one, or holds a
/// word a shell may pass on differently (an empty word, which Windows PowerShell 5.1 drops; a word ending in `\`, which
/// breaks the quoting of the next one).
fn single_command(command: &str, powershell: bool) -> Option<Vec<String>> {
    if !plain_command(command, powershell) {
        return None;
    }
    let mut all = split_commands_raw(command, dialect(powershell));
    if all.len() != 1 {
        return None;
    }
    let words = all.pop()?;
    let marker = |w: &String| [MARK_OPEN_SUBSHELL, MARK_OPEN_INLINE, MARK_CLOSE, MARK_TOO_DEEP, MARK_UNREADABLE].contains(&w.as_str());
    let odd = |w: &String| w.is_empty() || w.ends_with('\\') || marker(w);
    (!words.is_empty() && !words.iter().any(odd)).then_some(words)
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
    /// The commit `--match-head-commit` pins, when the command names one (its full sha).
    pub commit: Option<String>,
}

pub(crate) fn repo_shaped(r: &str) -> bool {
    let mut parts = r.split('/');
    let ok = |p: Option<&str>| p.is_some_and(|p| !p.is_empty() && p.len() <= 100 && p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) && p != "." && p != "..");
    ok(parts.next()) && ok(parts.next()) && parts.next().is_none()
}

fn full_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The words after the program as flag and value pairs: `--flag value` or `--flag=value` for a flag in `valued`, else
/// the lone word (a flag without a value, or a positional), which the caller allows or refuses. None when a flag that
/// takes a value has none.
fn options(words: &[String], valued: &[&str]) -> Option<Vec<(String, Option<String>)>> {
    let mut out = vec![];
    let mut i = 0;
    while i < words.len() {
        let w = words[i].as_str();
        match w.split_once('=') {
            Some((f, v)) if f.starts_with("--") && valued.contains(&f) => out.push((f.to_owned(), Some(v.to_owned()))),
            _ if valued.contains(&w) => {
                i += 1;
                out.push((w.to_owned(), Some(words.get(i)?.clone())));
            }
            _ => out.push((w.to_owned(), None)),
        }
        i += 1;
    }
    Some(out)
}

/// `gh pr merge <N> --repo <owner/name>` with only these flags: `--squash`, `--merge`, `--rebase`, `--delete-branch`
/// (and their one-letter forms) and `--match-head-commit <full sha>`. No free text (`--subject`, `--body`): a value PPM
/// reads as text is where a shell that splits words differently could slip a flag. `--admin` (past branch protection),
/// `--auto` (merges later, whatever CI says then) and anything else are not a merge a paper stands for.
pub(crate) fn parse_merge(command: &str, powershell: bool) -> Option<Merge> {
    let words = single_command(command, powershell)?;
    if words.len() < 4 || words[0] != "gh" || words[1] != "pr" || words[2] != "merge" {
        return None;
    }
    const VALUED: [&str; 3] = ["--repo", "-R", "--match-head-commit"];
    const BARE: [&str; 8] = ["--squash", "-s", "--merge", "-m", "--rebase", "-r", "--delete-branch", "-d"];
    let (mut repo, mut pr, mut commit) = (None, None, None);
    for (flag, value) in options(&words[3..], &VALUED)? {
        match (flag.as_str(), value) {
            ("--repo" | "-R", Some(v)) if repo.is_none() => repo = Some(v),
            ("--match-head-commit", Some(v)) if commit.is_none() => commit = Some(v),
            (f, None) if BARE.contains(&f) => {}
            (n, None) if !n.starts_with('-') && pr.is_none() => pr = Some(n.parse::<u64>().ok().filter(|n| (1..=99_999_999).contains(n))?),
            _ => return None,
        }
    }
    let repo = repo.filter(|r| repo_shaped(r))?;
    if commit.as_deref().is_some_and(|c| !full_sha(c)) {
        return None;
    }
    Some(Merge { repo, pr: pr?, commit: commit.map(|c| c.to_ascii_lowercase()) })
}

/// The draft file a message command sends, or why it is not a message a paper may lock. One of:
/// - `gh pr comment <N>`, `gh issue comment <N>` or `gh pr review <N> --comment`, with `--repo <owner/name>` and
///   `--body-file <file>`, nothing else (no approving review, no other text);
/// - `curl` posting `@<file>` (`--data-binary`, `--data`, `-d`) to a messaging service's `https://` address (Slack,
///   Telegram, Discord, Teams, mail APIs…), with only `-X POST`, `-H` headers and the quiet and fail flags.
pub(crate) fn message_draft(command: &str, powershell: bool) -> Result<String, String> {
    let words = single_command(command, powershell).ok_or("a message paper allows one plain command: no ;, &, |, redirection, $, backquote, brace, glob or line break")?;
    match words[0].as_str() {
        "gh" => {
            let kind = (words.get(1).map(String::as_str), words.get(2).map(String::as_str));
            let review = match kind {
                (Some("pr"), Some("comment")) | (Some("issue"), Some("comment")) => false,
                (Some("pr"), Some("review")) => true,
                _ => return Err("PPM locks only gh pr comment, gh issue comment and gh pr review --comment".into()),
            };
            let (mut number, mut repo, mut file, mut comment) = (false, false, None, false);
            for (flag, value) in options(&words[3..], &["--repo", "-R", "--body-file", "-F"]).ok_or("a flag has no value")? {
                match (flag.as_str(), value) {
                    ("--repo" | "-R", Some(r)) if !repo && repo_shaped(&r) => repo = true,
                    ("--body-file" | "-F", Some(f)) if file.is_none() => file = Some(f),
                    ("--comment" | "-c", None) if review && !comment => comment = true,
                    (n, None) if !n.starts_with('-') && !number && n.parse::<u64>().is_ok() => number = true,
                    (other, _) => return Err(format!("`{}` is not a flag a message paper allows", other.chars().take(40).collect::<String>())),
                }
            }
            if !number || !repo || (review && !comment) {
                return Err("it needs the number, --repo and, for a review, --comment".into());
            }
            file.ok_or_else(|| "it must send the draft with --body-file".into())
        }
        // In PowerShell `curl` may be Invoke-WebRequest and `@` starts a splat: only bash's curl. `-q` first, so curl
        // reads no `~/.curlrc` a chat could have written extra outputs or addresses into.
        "curl" if !powershell => {
            if words.get(1).map(String::as_str) != Some("-q") {
                return Err("curl must start with -q, so it reads no ~/.curlrc".into());
            }
            let (mut url, mut file) = (None, None);
            const VALUED: [&str; 7] = ["-X", "--request", "-H", "--header", "--data-binary", "--data", "-d"];
            const QUIET: [&str; 7] = ["-s", "--silent", "-S", "--show-error", "-sS", "-f", "--fail"];
            for (flag, value) in options(&words[2..], &VALUED).ok_or("a flag has no value")? {
                match (flag.as_str(), value) {
                    ("-X" | "--request", Some(m)) if m == "POST" => {}
                    // Only the body's type: a header carrying a key would put it on the card and in the paper book.
                    ("-H" | "--header", Some(h)) if h.to_ascii_lowercase().starts_with("content-type:") => {}
                    ("--data-binary" | "--data" | "-d", Some(v)) if file.is_none() && v.starts_with('@') => file = Some(v[1..].to_owned()),
                    (q, None) if QUIET.contains(&q) => {}
                    (u, None) if u.starts_with("https://") && url.is_none() => url = Some(u.to_owned()),
                    (other, _) => return Err(format!("`{}` is not something a message paper allows in curl", other.chars().take(40).collect::<String>())),
                }
            }
            let url = url.ok_or("curl must post to one https:// address")?;
            if !message_url(&url) {
                return Err("the address is not a messaging service's message address PPM knows (a Slack, Discord or Teams webhook, or Telegram sendMessage)".into());
            }
            file.ok_or_else(|| "curl must send the draft as @<file>".into())
        }
        _ => Err("a message paper allows only gh comments or reviews and curl to a messaging service: no interpreter or script, whose text the paper could not lock".into()),
    }
}

/// Whether `url` posts one message to a messaging service: its host matched exactly and the path that host posts a
/// message at (a Slack, Discord or Teams incoming webhook, Telegram's `sendMessage`). Any other method of those APIs
/// (Telegram's `setWebhook`, say) is not a message.
pub(crate) fn message_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let parts: Vec<&str> = path.split('/').collect();
    // `.` and `..` would let curl reach another path of the same host.
    if parts.iter().any(|p| matches!(*p, "." | "..")) {
        return false;
    }
    let word = |p: &str, extra: &[u8]| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || extra.contains(&b));
    const TEAMS: &str = ".webhook.office.com";
    match host {
        "hooks.slack.com" => parts.len() == 4 && parts[0] == "services" && parts[1..].iter().copied().all(|p| word(p, b"")),
        "discord.com" | "discordapp.com" => parts.len() == 4 && parts[0] == "api" && parts[1] == "webhooks" && !parts[2].is_empty() && parts[2].bytes().all(|b| b.is_ascii_digit()) && word(parts[3], b""),
        "api.telegram.org" => parts.len() == 2 && parts[0].len() > 3 && parts[0].starts_with("bot") && word(&parts[0][3..], b":") && parts[1] == "sendMessage",
        h if h.len() > TEAMS.len() && h.ends_with(TEAMS) && word(&h[..h.len() - TEAMS.len()], b"") => {
            parts.len() >= 2 && parts[0] == "webhookb2" && parts[1..].iter().copied().all(|p| word(p, b"@."))
        }
        _ => false,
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
    message_draft(command, powershell).ok()?;
    Some(Target { kind: "message", locked: json!({"tool": SHELL, "shell": shell, "kind": "message", "command": command}), label: "Send a message".into() })
}

/// A branch a merge paper may name: letters, digits and `-_./` only, so it goes into a GitHub address as it is.
fn branch_shaped(b: &str) -> bool {
    !b.is_empty() && b.len() <= 250 && !b.contains("..") && !b.starts_with('/') && b.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b'/'))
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
/// merge `base` and `head` (the branches GitHub named when the user signed), `blindCheck` and `declaredPaths` (the
/// money and rules paths the project declared then).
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
        if PROTECTED_BRANCHES.contains(&base) {
            return Err(format!("No paper may allow a merge into {base}: like a push there, the user signs it only when it happens."));
        }
        let declared: Vec<String> = match &args["declaredPaths"] {
            Value::Null => vec![],
            Value::Array(a) if a.iter().all(Value::is_string) && a.len() <= 100 => a.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
            _ => return Err("`declaredPaths` must be a list of paths.".into()),
        };
        let pinned = m.commit.as_deref().map(|c| format!(", commit {}", &c[..12])).unwrap_or_default();
        // The signer's own "this PR touches money or rules": then it needs a blind check whatever the project declares.
        let blind = args["blindCheck"] == true;
        let checked = if blind { ", after a blind check" } else { "" };
        return Ok(Target {
            kind: "merge",
            locked: json!({"tool": SHELL, "shell": shell, "kind": "merge", "command": command, "repo": m.repo, "pr": m.pr, "base": base, "head": head, "blindCheck": blind, "declaredPaths": declared}),
            label: format!("Merge PR #{} in {} ({head} into {base}{pinned}) once CI is green{checked}", m.pr, m.repo),
        });
    }
    if command.split_whitespace().take(3).collect::<Vec<_>>() == ["gh", "pr", "merge"] {
        return Err("A merge paper allows only one plain `gh pr merge <N> --repo <owner/name>` with --squash, --merge, --rebase, --delete-branch or --match-head-commit <full sha>; no --subject or --body text, never --admin or --auto.".into());
    }
    let sent = message_draft(command, powershell).map_err(|why| format!("Not a message a paper may lock: {why}."))?;
    let draft = &args["draft"];
    let path = draft["path"].as_str().map(str::trim).filter(|p| !p.is_empty()).ok_or("`draftFile` is required: a message paper locks the text of one draft file the command sends.")?;
    let sha = draft["sha256"].as_str().filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit())).ok_or("The draft file's sha256 is missing.")?;
    if is_secret_path(path) {
        return Err("The draft file is in a place that holds secrets.".into());
    }
    if sent != path {
        return Err("The command does not send the draft file, so the paper could not tell what it sends.".into());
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
