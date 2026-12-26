//! What one call does, as a paper names it, and the calls no paper may ever stand for.
//!
//! Two lists PPM keeps and no project, AI or paper can change:
//! - [`of_call`]: the calls a paper may stand for. For now: the two Settings actions that spend a scarce account
//!   grant (`claude_limit_reset`, `codex_reset_credit`), each locked to one account (and, when the paper names it, one
//!   grant). Any other call has no target, so no paper ever matches it and PPM asks (or refuses) as it always did.
//! - [`on_the_spot`]: what the user signs only at the moment it happens, never in advance (the user's own list):
//!   deploying to production, releasing publicly, writing or deleting real data, the vault, widening permissions and
//!   changing rules. It is checked before [`of_call`] everywhere a paper is signed or spent, so even a paper row
//!   written by hand into the database cannot open one of them.
use serde_json::{json, Value};

/// At most this many uses on one paper; one when the proposal names none.
pub(crate) const MAX_USES: i64 = 5;
/// A paper lasts at most this long after it is signed.
pub(crate) const MAX_SPAN_MS: i64 = 7 * 24 * 60 * 60_000;

/// The Settings actions a paper may stand for: each spends one grant of one account and changes nothing
/// else. Clearing the query log and removing a design app delete data, so they are not here (see [`on_the_spot`]).
pub(crate) const SIGNABLE_SETTINGS_ACTIONS: [&str; 2] = ["claude_limit_reset", "codex_reset_credit"];

/// The kinds of work the user signs only on the spot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OnTheSpot {
    DeployProduction,
    PublicRelease,
    RealDataWrite,
    RealDataDelete,
    Vault,
    WidenPermissions,
    RuleChange,
}

impl OnTheSpot {
    /// Every kind, so the tests prove each one is caught.
    #[cfg(test)]
    pub(crate) const ALL: [OnTheSpot; 7] = [
        Self::DeployProduction,
        Self::PublicRelease,
        Self::RealDataWrite,
        Self::RealDataDelete,
        Self::Vault,
        Self::WidenPermissions,
        Self::RuleChange,
    ];
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::DeployProduction => "deploying to production",
            Self::PublicRelease => "a public release",
            Self::RealDataWrite => "writing real data",
            Self::RealDataDelete => "deleting data",
            Self::Vault => "the vault or a stored secret",
            Self::WidenPermissions => "widening permissions or a chat's mode",
            Self::RuleChange => "changing rules",
        }
    }
}

/// The call a paper stands for, with only the parts the paper locks.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Target {
    /// The kind of work, as the paper book stores it.
    pub kind: &'static str,
    /// The locked parts, in one canonical JSON object: what the paper stores and what a call is compared with.
    pub locked: Value,
    /// One line for the user: what the paper allows.
    pub label: String,
}

pub(crate) fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v[key].as_str().map(str::trim).filter(|s| !s.is_empty())
}

/// The target of a real call, or None when no paper may stand for it (most calls). `tool` is the tool name the place
/// that asks sees (`settings_run`, `Bash`, `PowerShell`, `ppm:session_collab`), `input` its arguments.
pub(crate) fn of_call(tool: &str, input: &Value) -> Option<Target> {
    if on_the_spot(tool, input).is_some() {
        return None;
    }
    let bare = bare_tool(tool);
    if super::target_shell::is_shell_tool(bare) {
        return super::target_shell::of_call(bare, input);
    }
    if bare == SESSION_COLLAB {
        return session_message_of_call(input);
    }
    let t = for_paper(tool, input).ok()?;
    // The pane's own validation of the whole call: one it would refuse has no target either. The call's own grant is
    // part of it.
    crate::assistant::settings_actions::plan(input).ok()?;
    Some(t)
}

/// The session-tool card name a chat-to-chat message asks under (`collab/approvals.rs`).
pub(crate) const SESSION_COLLAB: &str = "session_collab";

/// What a paper may allow, for the tool description and refusals.
const ONLY: &str = "A paper may allow only: settings_run with action claude_limit_reset or codex_reset_credit; a shell command that sends a message out with a draft file; `gh pr merge` once CI is green; or send_to_session with an exact message.";

/// The target a paper may lock for `tool` with `args`, or why no paper may stand for it. `args` is either what the
/// proposal names or the stored target itself (the check that a stored row is still one PPM signs).
pub(crate) fn for_paper(tool: &str, args: &Value) -> Result<Target, String> {
    if let Some(kind) = on_the_spot(tool, args) {
        return Err(format!("No paper may allow {}: the user signs that only when it happens.", kind.label()));
    }
    let bare = bare_tool(tool);
    if super::target_shell::is_shell_tool(bare) || bare == super::target_shell::SHELL {
        return super::target_shell::for_paper(bare, args);
    }
    if matches!(bare, SESSION_COLLAB | "send_to_session") {
        return session_message_for_paper(args);
    }
    if bare != crate::assistant::settings_actions::RUN_TOOL {
        return Err(ONLY.into());
    }
    let action = text(args, "action").filter(|a| SIGNABLE_SETTINGS_ACTIONS.contains(a)).ok_or(ONLY)?;
    let account = text(args, "accountId").ok_or("`accountId` is required: a paper is for one account.")?;
    let grant = match &args["grantId"] {
        Value::Null => None,
        Value::String(g) if !g.trim().is_empty() => Some(g.trim()),
        _ => return Err("`grantId` must be a grant id, or left out.".into()),
    };
    // The pane's own checks of the account and grant ids, with any well-formed grant standing in for one not given.
    let planned = crate::assistant::settings_actions::plan(&json!({"action": action, "accountId": account, "grantId": grant.unwrap_or("any")}))?;
    let label = match grant {
        Some(g) => format!("{} (account {account}, grant {g})", planned.label),
        None => format!("{} (account {account})", planned.label),
    };
    let tool = crate::assistant::settings_actions::RUN_TOOL;
    Ok(Target { kind: "settings_action", locked: json!({"tool": tool, "action": action, "accountId": account, "grantId": grant}), label })
}

/// Whether the paper's locked target covers this call's. Anything differing is no match: "nearly the same" never passes.
/// - A Settings action: the same tool, action and account; a grant the paper names must be the call's grant, and a
///   paper that names none takes the call's grant as it comes (the grant id is often not known when the user signs).
/// - A shell command: the same shell and kind and the very same command (and, for a merge, the same repo and PR).
/// - A message to a chat: the same chat and the same text (its sha256).
pub(crate) fn covers(paper: &Value, call: &Value) -> bool {
    let same = |k: &str| paper[k].is_string() && paper[k] == call[k];
    if !same("tool") {
        return false;
    }
    match paper["tool"].as_str() {
        Some(super::target_shell::SHELL) => {
            same("shell") && same("kind") && same("command") && (paper["kind"] != "merge" || (same("repo") && paper["pr"].is_u64() && paper["pr"] == call["pr"]))
        }
        Some(SESSION_COLLAB) => same("target") && same("textSha256"),
        _ => {
            if !(same("action") && same("accountId")) {
                return false;
            }
            match &paper["grantId"] {
                Value::Null => true,
                g => *g == call["grantId"],
            }
        }
    }
}

/// A message to one chat (`send_to_session`, or one a chat with more permissions gets), locked to that chat and to the
/// sha256 of its exact text. The proposal names `sessionId` and `message`; a stored target names `target` and
/// `textSha256`.
fn session_message_for_paper(args: &Value) -> Result<Target, String> {
    let target = text(args, "sessionId").or_else(|| text(args, "target")).ok_or("`sessionId` is required: the chat the message goes to.")?;
    if target.len() > 200 || !target.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err("`sessionId` is not a chat id.".into());
    }
    let sha = match (args["message"].as_str(), text(args, "textSha256")) {
        // The secret guard stands whatever a paper says: such a message is shown to the user each time, never signed
        // in advance (and a card never carries a secret).
        (Some(m), _) if crate::collab::assistant_guards::looks_like_secret(m, &[]) => {
            return Err("The message looks like it carries a secret (a key, token or password), so no paper may allow it: PPM shows such a message to the user each time.".into())
        }
        (Some(m), _) if !m.trim().is_empty() => super::store::sha256_hex(m),
        (None, Some(h)) if h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()) => h.to_ascii_lowercase(),
        _ => return Err("`message` is required: the exact text the paper allows.".into()),
    };
    // The mode the target chat ran in when the user signed (read by PPM when proposing, never taken from the AI): the
    // message goes only while it still runs in that mode (`gate::same_mode`). A paper signed before modes were locked
    // names none.
    let mode = match &args["targetMode"] {
        Value::Null => None,
        Value::String(m) if !m.is_empty() && m.len() <= 40 && m.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') => Some(m.clone()),
        _ => return Err("`targetMode` must be a permission mode.".into()),
    };
    let short: String = target.chars().take(8).collect();
    let mut locked = json!({"tool": SESSION_COLLAB, "target": target, "textSha256": sha});
    let mut label = format!("Send chat {short} one exact message (sha256 {})", &sha[..12]);
    if let Some(mode) = mode {
        label.push_str(&format!(" while it runs in {mode}"));
        locked["targetMode"] = json!(mode);
    }
    Ok(Target { kind: "session_message", locked, label })
}

/// A chat-to-chat message card (`kind` message or escalation) as a paper sees it.
fn session_message_of_call(input: &Value) -> Option<Target> {
    if !matches!(input["kind"].as_str(), Some("message" | "escalation")) {
        return None;
    }
    let message = input["message"].as_str()?;
    session_message_for_paper(&json!({"sessionId": input["targetSessionId"], "message": message})).ok()
}

/// Which on-the-spot kind a call is, if any: PPM's floor, checked before any paper is looked at.
pub(crate) fn on_the_spot(tool: &str, input: &Value) -> Option<OnTheSpot> {
    let bare = bare_tool(tool);
    if super::target_shell::is_shell_tool(bare) {
        if let Some(command) = text(input, "command") {
            return super::target_shell::on_the_spot(command, bare == "PowerShell");
        }
    }
    match bare {
        "db_execute" | "db_write" | "db_write_rows" => return Some(OnTheSpot::RealDataWrite),
        "settings_run" => {
            return match text(input, "action") {
                Some("query_log_clear" | "design_app_remove") => Some(OnTheSpot::RealDataDelete),
                _ => None,
            }
        }
        "rules_change" | "rules_propose" | "agent_rules_propose" | "org_rules_propose" | "org_member_update" => return Some(OnTheSpot::RuleChange),
        "session_set_mode" | "settings_set" | "settings_undo" | "paper_propose" => return Some(OnTheSpot::WidenPermissions),
        _ => {}
    }
    if bare.starts_with("vault_") {
        return Some(OnTheSpot::Vault);
    }
    // A shell command, whichever tool carries it.
    let command = text(input, "command").or_else(|| text(input, "cmd")).or_else(|| text(input, "script"))?;
    shell_on_the_spot(command)
}

/// The tool name without its server prefix: `mcp__ppm-assistant__settings_run` and `ppm_assistant:settings_run` are
/// both `settings_run`.
pub(crate) fn bare_tool(tool: &str) -> &str {
    let after_mcp = tool.rsplit("__").next().unwrap_or(tool);
    after_mcp.rsplit(':').next().unwrap_or(after_mcp)
}

/// The on-the-spot kind of a shell command, read from its words. It errs toward "on the spot": a command that only
/// mentions a release word is held for the user, never the other way round.
pub(crate) fn shell_on_the_spot(command: &str) -> Option<OnTheSpot> {
    let c = command.to_ascii_lowercase();
    let c = c.split_whitespace().collect::<Vec<_>>().join(" ");
    let has = |w: &str| c.contains(w);
    let any = |ws: &[&str]| ws.iter().any(|w| has(w));
    if any(&["ak secrets", "vault ", "ppm vault", "security find-generic-password", "credential", ".ssh/", "id_rsa", ".env"]) {
        return Some(OnTheSpot::Vault);
    }
    if any(&["npm publish", "bun publish", "cargo publish", "pnpm publish", "yarn publish", "gh release create", "gh release upload", "gh release edit", "release.sh", "npm dist-tag", "twine upload", "docker push"]) {
        return Some(OnTheSpot::PublicRelease);
    }
    if (has("deploy") && any(&["prod", "production", "live"])) || any(&["--prod", "kubectl apply", "terraform apply", "helm upgrade"]) {
        return Some(OnTheSpot::DeployProduction);
    }
    if any(&["drop table", "drop database", "delete from", "truncate ", "rm -rf", "rm -fr", "remove-item", "rmdir /s", "del /s", "git push --force", "git push -f", "git reset --hard", "git clean -f"]) {
        return Some(OnTheSpot::RealDataDelete);
    }
    if any(&["insert into", "alter table", "replace into", "ppm.db", "ppm-rs.db"]) || (has("update ") && has(" set ")) {
        return Some(OnTheSpot::RealDataWrite);
    }
    if any(&["chmod ", "chown ", "icacls", "sudo ", "runas ", "bypasspermissions", "--dangerously", "full_mode", "machine_guard"]) {
        return Some(OnTheSpot::WidenPermissions);
    }
    if any(&["claude.md", "agents.md", ".ppm/child.md", ".ppm/rules", "approvals.yml"]) && any(&[">", "tee ", "set-content", "out-file", "sed -i", "mv ", "cp "]) {
        return Some(OnTheSpot::RuleChange);
    }
    None
}

#[cfg(test)]
#[path = "target_tests.rs"]
mod tests;
