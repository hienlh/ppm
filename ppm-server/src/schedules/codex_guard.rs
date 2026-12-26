//! The machine guard for a scheduled Codex run, as a chat's Codex turn applies it (`chat/socket.rs`).
//!
//! A schedule has nobody to answer a card, so it declines every command and patch Codex asks about. In Bypass, Codex
//! asks about nothing unless PPM tells it to (`approvalPolicy: untrusted`), and so a scheduled command never met the
//! guard. Now Bypass brings commands to PPM while the guard is on: the guard judges each command first, and when only the
//! guard brought them a call it lets through is accepted at once, as Bypass would have run it.

use crate::Server;
use serde_json::{json, Value};
use std::path::Path;

/// How a scheduled Codex run is asked about its calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Policy {
    /// Bypass brings its calls to PPM (`codex::permission`'s `limits_in_bypass`): for the Smart hard limits or the guard.
    pub(crate) bring_calls: bool,
    /// Only the guard brought them: what it lets through runs.
    pub(crate) guard_only: bool,
}

/// `mode`: the schedule's permission mode (Bypass unless set). `limits_in_bypass`: the Smart hard-limit switch.
pub(crate) fn policy(mode: &str, limits_in_bypass: bool, guard_on: bool) -> Policy {
    Policy { bring_calls: limits_in_bypass || guard_on, guard_only: guard_on && !limits_in_bypass && mode == "bypassPermissions" }
}

/// The policy for a run starting now, with this machine's guard settings.
pub(crate) fn policy_now(s: &Server, mode: &str) -> Policy {
    policy(mode, crate::chat::smart::limits_in_bypass(s, false), crate::machine_guard::settings_now(s).any_on())
}

/// Whether `method` is one of Codex's command or patch approval requests (old and new protocol).
pub(crate) fn is_call_approval(method: &str) -> bool {
    matches!(method, "execCommandApproval" | "applyPatchApproval" | "item/commandExecution/requestApproval" | "item/fileChange/requestApproval")
}

/// Whether a scheduled run accepts an approval Codex asks for one of the user's own MCP tool calls. Only when the guard
/// alone made Bypass ask (`untrusted`): Bypass (`never`) ran those calls unasked before the guard, and the guard judges
/// commands, not MCP tools. Every other mode declines them, as nobody answers a schedule's card.
pub(crate) fn accepts_mcp_calls(policy: Policy) -> bool {
    policy.guard_only
}

/// The `result` for a command or patch approval request `params` of a run in `cwd`.
pub(crate) async fn answer(s: &Server, run_id: i64, cwd: &Path, method: &str, params: &Value, policy: Policy) -> Value {
    let legacy = !method.contains('/');
    let decision = |yes: bool| match (legacy, yes) {
        (true, true) => "approved",
        (true, false) => "denied",
        (false, true) => "accept",
        (false, false) => "decline",
    };
    if method.contains("ommand") {
        let cwd = params["cwd"].as_str().filter(|c| !c.is_empty()).map(Path::new).unwrap_or(cwd);
        let line = crate::machine_guard::codex_command_line(&params["command"]);
        if let Some(refusal) = crate::machine_guard::refusal_for(s, "Bash", &json!({"command": line}), cwd).await {
            log_warn!("machine-guard", "schedule run={run_id} refused a codex command ({})", refusal.rule());
            return json!({"decision": decision(false)});
        }
    }
    json!({"decision": decision(policy.guard_only)})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bypass_brings_calls_while_the_guard_is_on() {
        assert_eq!(policy("bypassPermissions", false, true), Policy { bring_calls: true, guard_only: true });
        assert_eq!(policy("bypassPermissions", true, true), Policy { bring_calls: true, guard_only: false });
        assert_eq!(policy("bypassPermissions", false, false), Policy { bring_calls: false, guard_only: false });
        assert_eq!(policy("acceptEdits", false, true), Policy { bring_calls: true, guard_only: false });
        let params = crate::codex::permission(None, None, false, policy("bypassPermissions", false, true).bring_calls).unwrap();
        assert_eq!(params["approvalPolicy"], "untrusted", "Bypass asks PPM about each command while the guard is on");
    }

    #[test]
    fn bypass_schedule_accepts_user_mcp_calls_only_when_the_guard_alone_made_it_ask() {
        assert!(accepts_mcp_calls(policy("bypassPermissions", false, true)));
        // The Smart hard limits ask on purpose, and other modes never ran them unasked: declined, as before.
        assert!(!accepts_mcp_calls(policy("bypassPermissions", true, true)));
        assert!(!accepts_mcp_calls(policy("acceptEdits", false, true)));
        assert!(!accepts_mcp_calls(policy("default", false, false)));
    }

    /// The default guard (`block_ppm_db` on) refuses a scheduled command that opens the live database in Bypass, and lets
    /// an ordinary one run; outside Bypass, or with the hard limits on, the schedule declines as it always has.
    #[tokio::test]
    async fn schedule_runs_apply_the_ppm_db_guard() {
        let home = tempfile::tempdir().unwrap();
        let s = crate::test_server(home.path());
        let live_db = s.home.join("ppm-rs.db");
        let guard_only = policy("bypassPermissions", false, true);
        let cwd = home.path();
        for (method, no, yes) in [
            ("item/commandExecution/requestApproval", "decline", "accept"),
            ("execCommandApproval", "denied", "approved"),
        ] {
            let opens_db = json!({"command": ["sqlite3", live_db.to_string_lossy(), ".tables"]});
            assert_eq!(answer(&s, 1, cwd, method, &opens_db, guard_only).await, json!({"decision": no}), "{method}");
            let opens_db_line = json!({"command": format!("sqlite3 {} .tables", live_db.display())});
            assert_eq!(answer(&s, 1, cwd, method, &opens_db_line, guard_only).await, json!({"decision": no}), "{method}");
            let ordinary = json!({"command": ["make", "build"]});
            assert_eq!(answer(&s, 1, cwd, method, &ordinary, guard_only).await, json!({"decision": yes}), "{method}");
            let asked = policy("acceptEdits", false, true);
            assert_eq!(answer(&s, 1, cwd, method, &ordinary, asked).await, json!({"decision": no}), "{method}");
        }
        let patch = json!({"fileChanges": {}});
        assert_eq!(answer(&s, 1, cwd, "item/fileChange/requestApproval", &patch, guard_only).await, json!({"decision": "accept"}));
        assert_eq!(answer(&s, 1, cwd, "applyPatchApproval", &patch, policy("default", false, true)).await, json!({"decision": "denied"}));
        assert!(is_call_approval("item/fileChange/requestApproval") && !is_call_approval("mcpServer/elicitation/request"));
    }
}
