//! The check every tool call of a night's chat goes through, before anything else in the chat's PreToolUse hook
//! (`chat/socket.rs`, the `approve-write` callback, which Claude registers for every tool in every mode).
//!
//! A night's chats run in Bypass so ordinary work needs no card (nobody is awake to answer one). This hook is their
//! fence: the dangerous list at *Off* and *Manager decides*, and PPM's hard limits at every level, refused rather than
//! asked because an unattended turn never shows a card.

use super::danger::CallContext;
use super::policy::{decide, Verdict};
use super::settings::Autonomy;
use super::store;
use crate::smart_approval::smart_call::claude_smart_call;
use crate::Server;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// `Some(reason)` when the call must not run; `None` when the chat's own pipeline decides.
pub(crate) async fn check_claude(s: &Server, session: &str, tool: &str, input: &Value, hook_cwd: Option<&str>) -> Option<String> {
    let (s2, session, tool, input, hook_cwd) =
        (s.clone(), session.to_owned(), tool.to_owned(), input.clone(), hook_cwd.map(str::to_owned));
    tokio::task::spawn_blocking(move || check_blocking(&s2, &session, &tool, &input, hook_cwd.as_deref()))
        .await
        .unwrap_or_else(|_| Some("Overnight: PPM could not check this call, so it was not run.".into()))
}

fn check_blocking(s: &Server, session: &str, tool: &str, input: &Value, hook_cwd: Option<&str>) -> Option<String> {
    if tool.is_empty() || tool == "AskUserQuestion" {
        return None;
    }
    let db = match crate::storage::open_known(&s.home, Some(s.db_id)) {
        Ok(db) => db,
        // Not knowing whether the chat works for a night is not knowing whether it may push.
        Err(_) => return fail_closed_if_overnight(s, hook_cwd),
    };
    let binding = match store::binding(&db, session) {
        Ok(Some(b)) => b,
        Ok(None) => return None,
        Err(_) => return Some("Overnight: PPM could not read this night's rules, so the call was not run.".into()),
    };
    let Some(worktree) = binding.item.worktree.clone() else {
        return Some("Overnight: this item has no worktree yet, so nothing may run.".into());
    };
    let branches: Vec<String> = store::items(&db, &binding.night.id)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| i.branch)
        .collect();
    let commands = binding.settings.dangerous.commands();
    let paths = binding.settings.dangerous.paths();
    let cwd = hook_cwd.unwrap_or(&worktree);
    let forbidden = shared_git_dirs(Path::new(&worktree));
    let ppm_home = s.home.to_path_buf();
    let ctx = CallContext {
        worktree: Path::new(&worktree),
        night_branches: &branches,
        extra_commands: &commands,
        extra_paths: &paths,
        cwd: Some(Path::new(cwd)),
        forbidden: &forbidden,
        secrets: std::slice::from_ref(&ppm_home),
    };
    let call = claude_smart_call(tool, input, Some(cwd));
    let level = binding.settings.autonomy;
    let now = super::now_ms();
    let item = Some(binding.item.id.as_str());
    let text = crate::smart_approval::smart_call::call_text(&call);
    let base = json!({"sessionId": session, "tool": tool, "call": truncate(&text, 2000), "cwd": cwd, "branch": binding.item.branch, "autonomy": level.key()});
    // PPM's hard limits apply at every level; at night they are refused (no card can be answered).
    let limits = crate::chat::smart::fixed_hard_limits(s, tool, input, &worktree, Some(cwd));
    let verdict = decide(level, &binding.settings.dangerous.enabled(), &call, &ctx);
    match verdict {
        Verdict::Defer { hits, message } => {
            let mut d = base.clone();
            d["categories"] = json!(hits.iter().map(|h| h.category.key()).collect::<Vec<_>>());
            d["reasons"] = json!(hits.iter().map(|h| h.reason.clone()).collect::<Vec<_>>());
            let _ = store::add_event(&db, &binding.night.id, item, now, "deferred", &d);
            super::announce(s, &binding.night.project);
            Some(message)
        }
        Verdict::Refuse { message } => {
            let mut d = base.clone();
            d["reason"] = json!(message);
            let _ = store::add_event(&db, &binding.night.id, item, now, "refused", &d);
            Some(message)
        }
        Verdict::Allow { outbound } => {
            if !limits.is_empty() {
                let reasons: Vec<String> = limits.iter().map(|h| format!("{} ({})", h.category.as_str(), h.reason)).collect();
                let message = format!(
                    "Overnight: refused. PPM's hard limits stop this call at every level, and at night nobody can approve it: {}. \
                     Write in NOTES.md what you needed and carry on with everything else.",
                    reasons.join("; ")
                );
                let mut d = base.clone();
                d["hardLimits"] = json!(reasons);
                d["reason"] = json!(message);
                let _ = store::add_event(&db, &binding.night.id, item, now, "refused", &d);
                return Some(message);
            }
            if !outbound.is_empty() {
                // At No limits the call runs; it is logged first, and in the project's journal.
                let mut d = base;
                d["categories"] = json!(outbound.iter().map(|h| h.category.key()).collect::<Vec<_>>());
                d["reasons"] = json!(outbound.iter().map(|h| h.reason.clone()).collect::<Vec<_>>());
                let _ = store::add_event(&db, &binding.night.id, item, now, "outbound", &d);
                journal_outbound(s, &binding.night.project, level, &binding.item.title, &text, &outbound);
                super::announce(s, &binding.night.project);
            }
            None
        }
    }
}

/// What a night's chat CLI is started with at *Off* and *Manager decides* (review M1): no way to authenticate to a
/// remote. The hook refuses a push it recognises; this is for the one it does not (a script, a tool that pushes on
/// its own). ssh and gh read an empty `SSH_AUTH_SOCK`/`GH_TOKEN`/`GITHUB_TOKEN` as unset; git gets `false` for its ssh
/// and askpass programs, no terminal prompt, and its credential helpers cleared (an empty `credential.helper` resets
/// the list). A stored `gh auth login` or a key without a passphrase is still on the disk: a sandbox comes later
/// (design §5.5).
pub(crate) const NIGHT_ENV: &[(&str, &str)] = &[
    ("SSH_AUTH_SOCK", ""),
    ("GH_TOKEN", ""),
    ("GITHUB_TOKEN", ""),
    ("GIT_SSH_COMMAND", "false"),
    ("GIT_ASKPASS", "false"),
    ("SSH_ASKPASS", "false"),
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GIT_CONFIG_COUNT", "1"),
    ("GIT_CONFIG_KEY_0", "credential.helper"),
    ("GIT_CONFIG_VALUE_0", ""),
];

/// [`NIGHT_ENV`] when `session` is the chat of a night item below *No limits*; nothing otherwise, or when the
/// database cannot be read (the hook then refuses every call of a night's folder anyway).
pub(crate) fn chat_env(s: &Server, session: &str) -> Vec<(&'static str, String)> {
    let level = crate::storage::open_known(&s.home, Some(s.db_id))
        .ok()
        .and_then(|db| store::binding(&db, session).ok().flatten())
        .map(|b| b.settings.autonomy);
    match level {
        Some(l) if l != Autonomy::NoLimits => NIGHT_ENV.iter().map(|(k, v)| (*k, (*v).to_owned())).collect(),
        _ => Vec::new(),
    }
}

/// The repository's common git dir (its config, hooks and every branch) and, when that is `<repo>/.git`, the main
/// checkout. A night's worktree shares both with the user's own work.
fn shared_git_dirs(worktree: &Path) -> Vec<PathBuf> {
    let out = std::process::Command::new("git")
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .current_dir(worktree)
        .output();
    let Some(dir) = out.ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned()) else {
        return Vec::new();
    };
    let dir = PathBuf::from(dir);
    let mut dirs = vec![dir.clone()];
    if dir.file_name().is_some_and(|n| n == ".git") {
        dirs.extend(dir.parent().map(Path::to_path_buf));
    }
    dirs
}

/// The database could not be opened: refuse when the call runs under a night's folder, where the fence must hold.
fn fail_closed_if_overnight(s: &Server, cwd: Option<&str>) -> Option<String> {
    let root = super::worktree::root(&s.home);
    cwd.filter(|c| Path::new(c).starts_with(&root))
        .map(|_| "Overnight: PPM could not open its database to check this call, so it was not run.".to_owned())
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_owned()
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

/// One journal line per outbound call at *No limits*: the user reads the journal instead of asking what happened.
fn journal_outbound(s: &Server, project: &str, level: Autonomy, item: &str, call: &str, hits: &[super::danger::Hit]) {
    let what = hits.iter().map(|h| h.category.label().to_lowercase()).collect::<Vec<_>>().join(", ");
    let line = format!("- [{}] Overnight, {item}: {what} — `{}`", level.badge(), truncate(call, 160).replace('`', "'"));
    super::night::journal_line(s, project, &line);
}
