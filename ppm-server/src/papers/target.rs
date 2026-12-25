//! What one call does, as a paper names it, and the calls no paper may ever stand for.
//!
//! Two lists PPM keeps and no project, AI or paper can change:
//! - [`of_call`]: the calls a paper may stand for. This wave: the two Settings actions that spend a scarce account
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

/// The Settings actions a paper may stand for in this wave: each spends one grant of one account and changes nothing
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

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v[key].as_str().map(str::trim).filter(|s| !s.is_empty())
}

/// The target of a real call, or None when no paper may stand for it (most calls). `tool` is the tool name the place
/// that asks sees (`settings_run`), `input` its arguments. The call's own grant is part of it.
pub(crate) fn of_call(tool: &str, input: &Value) -> Option<Target> {
    let t = for_paper(tool, input).ok()?;
    // The pane's own validation of the whole call: one it would refuse has no target either.
    crate::assistant::settings_actions::plan(input).ok()?;
    Some(t)
}

/// The target a paper may lock for `tool` with `args`, or why no paper may stand for it. Unlike a real call, the grant
/// may be left out: the user often signs before the account's grant id is known.
pub(crate) fn for_paper(tool: &str, args: &Value) -> Result<Target, String> {
    if let Some(kind) = on_the_spot(tool, args) {
        return Err(format!("No paper may allow {}: the user signs that only when it happens.", kind.label()));
    }
    const ONLY: &str = "In this version a paper may allow only settings_run with action claude_limit_reset or codex_reset_credit.";
    if bare_tool(tool) != crate::assistant::settings_actions::RUN_TOOL {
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

/// Whether the paper's locked target covers this call's: the same tool, action and account; a grant the paper names
/// must be the call's grant, and a paper that names none takes the call's grant as it comes (the grant id is often
/// not known when the user signs). Anything else differing is no match: "nearly the same" never passes.
pub(crate) fn covers(paper: &Value, call: &Value) -> bool {
    let same = |k: &str| paper[k].is_string() && paper[k] == call[k];
    if !(same("tool") && same("action") && same("accountId")) {
        return false;
    }
    match &paper["grantId"] {
        Value::Null => true,
        g => *g == call["grantId"],
    }
}

/// Which on-the-spot kind a call is, if any: PPM's floor, checked before any paper is looked at.
pub(crate) fn on_the_spot(tool: &str, input: &Value) -> Option<OnTheSpot> {
    let bare = bare_tool(tool);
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
fn bare_tool(tool: &str) -> &str {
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
