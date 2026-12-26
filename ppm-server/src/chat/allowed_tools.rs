//! Claude `--allowedTools`, `--disallowedTools`, and PPM-owned MCP `PreToolUse` pre-approval lists.
//! Exact port of `src/providers/claude-agent-sdk-query-options.ts` (`READ_ONLY_TOOLS`,
//! `allowedToolsFor`, `CLAUDE_TAB_TOOLS`, `CLAUDE_DB_TOOLS`, `CLAUDE_SESSION_COLLAB_TOOLS`,
//! `CLAUDE_SPEC_TOOLS`), `src/providers/claude-builtin-cron.ts` (`hiddenBuiltinCronTools`),
//! and `claude-agent-sdk.ts` `preToolUseHook` (pin `b22b8718`).

pub(crate) const CLAUDE_DESIGN_CHECK_TOOL: &str = "mcp__ppm-design__design_check";
pub(crate) const EXTENSION_MCP_TOOL_PATTERN: &str = "mcp__ppm-ext__*";

/// Claude Code's built-in cron tools hidden via `--disallowedTools` when PPM's own
/// `session_schedule_create` tool is attached and `ai.hide_builtin_cron` is not `false`.
/// Leaves `ScheduleWakeup` untouched so `/loop` keeps working (`shared/session-schedule-tools.ts`).
pub(crate) const CLAUDE_BUILTIN_CRON_TOOLS: [&str; 3] = ["CronCreate", "CronList", "CronDelete"];

/// Built-in read-only tools allowed without asking in non-restricted, non-design chats.
pub(crate) const READ_ONLY_TOOLS: [&str; 6] = [
    "Read",
    "Glob",
    "Grep",
    "WebSearch",
    "WebFetch",
    "ToolSearch",
];

const WRITE_TOOLS: [&str; 7] = [
    "Write",
    "Edit",
    "Bash",
    "Agent",
    "Skill",
    "TodoWrite",
    "AskUserQuestion",
];

const TEAM_TOOLS: [&str; 7] = [
    "TeamCreate",
    "TeamDelete",
    "SendMessage",
    "TaskCreate",
    "TaskUpdate",
    "TaskList",
    "TaskGet",
];

const MCP_TOOLS: [&str; 1] = ["mcp__*"];

/// Exact 17 `TAB_TOOLS` on `ppm-tabs` (pin `b22b8718`), plus ppm-rs's own `list_tabs`, `close_tabs`, `ppm_logs_search`, `usage_breakdown`,
/// `find_references` and `next_step`.
/// `browser_*` tools also live on `ppm-tabs` and are deliberately excluded here so they stay
/// gated by `PreToolUse` / approval cards in non-bypass modes.
pub(crate) const CLAUDE_TAB_TOOLS: [&str; 23] = [
    "mcp__ppm-tabs__open_file",
    "mcp__ppm-tabs__open_preview",
    "mcp__ppm-tabs__open_url",
    "mcp__ppm-tabs__open_branch_review",
    "mcp__ppm-tabs__list_tabs",
    "mcp__ppm-tabs__close_tabs",
    "mcp__ppm-tabs__read_terminal",
    "mcp__ppm-tabs__run_in_terminal",
    "mcp__ppm-tabs__search_sessions",
    "mcp__ppm-tabs__list_session_turns",
    "mcp__ppm-tabs__read_session_turns",
    "mcp__ppm-tabs__memory_search",
    "mcp__ppm-tabs__memory_read",
    "mcp__ppm-tabs__memory_write",
    "mcp__ppm-tabs__memory_forget",
    "mcp__ppm-tabs__journal_append",
    "mcp__ppm-tabs__journal_read",
    "mcp__ppm-tabs__journal_write_section",
    "mcp__ppm-tabs__work_stats",
    "mcp__ppm-tabs__ppm_logs_search",
    "mcp__ppm-tabs__usage_breakdown",
    "mcp__ppm-tabs__find_references",
    "mcp__ppm-tabs__next_step",
];

/// Exact 3 `DB_TOOLS` on `ppm-db` (pin `b22b8718`).
/// `db_execute` asks the user with PPM's own SQL + password card inside `/api/db-tools-mcp`.
pub(crate) const CLAUDE_DB_TOOLS: [&str; 3] = [
    "mcp__ppm-db__db_query",
    "mcp__ppm-db__open_query",
    "mcp__ppm-db__db_execute",
];

/// Exact 34 `SESSION_SERVER_TOOLS` on `ppm-sessions` (pin `76b70b9d1`), plus ppm-rs's own `overnight_propose` (ppm/162)
/// and the signed-paper tools `paper_use` and `blind_check_submit` (ppm/482), and three of the tools that replace the `ppm`
/// commands a chat's shell can no longer run (`collab::cli_tools`); the other four are in
/// `CLAUDE_SESSION_TOOLS_ASKED_FIRST`.
pub(crate) const CLAUDE_SESSION_COLLAB_TOOLS: [&str; 50] = [
    // SESSION_COLLAB_TOOLS (4)
    "mcp__ppm-sessions__create_session",
    "mcp__ppm-sessions__send_to_session",
    "mcp__ppm-sessions__session_status",
    "mcp__ppm-sessions__design_screenshot",
    // Review links of a design: creating one asks the user on a card inside the tool; list and revoke run at once.
    "mcp__ppm-sessions__design_share_create",
    "mcp__ppm-sessions__design_share_list",
    "mcp__ppm-sessions__design_share_revoke",
    // SESSION_SCHEDULE_TOOLS (6)
    "mcp__ppm-sessions__session_schedule_create",
    "mcp__ppm-sessions__session_schedule_list",
    "mcp__ppm-sessions__session_schedule_delete",
    "mcp__ppm-sessions__session_schedule_set_enabled",
    "mcp__ppm-sessions__session_schedule_propose_script",
    "mcp__ppm-sessions__session_schedule_claim",
    // REPORT_TO_ASSISTANT_TOOL + CARD_TOOLS (4)
    "mcp__ppm-sessions__report_to_assistant",
    "mcp__ppm-sessions__report_withdraw",
    "mcp__ppm-sessions__report_update",
    "mcp__ppm-sessions__report_reply",
    // OPEN_FOR_USER_TOOLS (1)
    "mcp__ppm-sessions__open_for_user",
    // AI_MESSAGE_TOOLS (2): a manager writes to the Assistant or another project's manager (ppm/373)
    "mcp__ppm-sessions__message_assistant",
    "mcp__ppm-sessions__message_manager",
    // VAULT_TOOLS (3)
    "mcp__ppm-sessions__vault_list",
    "mcp__ppm-sessions__vault_read",
    "mcp__ppm-sessions__vault_propose",
    // PPM_TASK_TOOLS (10)
    "mcp__ppm-sessions__ppm_task_list",
    "mcp__ppm-sessions__ppm_task_get",
    "mcp__ppm-sessions__ppm_task_project",
    "mcp__ppm-sessions__ppm_task_create",
    "mcp__ppm-sessions__ppm_task_update",
    "mcp__ppm-sessions__ppm_task_close",
    "mcp__ppm-sessions__ppm_task_reorder",
    "mcp__ppm-sessions__ppm_task_undo",
    "mcp__ppm-sessions__ppm_task_project_update",
    "mcp__ppm-sessions__ppm_task_notify_manager",
    // ORG_SESSION_TOOLS (3)
    "mcp__ppm-sessions__org_rules_propose",
    "mcp__ppm-sessions__org_member_update",
    "mcp__ppm-sessions__org_member_add",
    // CHAT_MODE_TOOLS (1)
    "mcp__ppm-sessions__session_set_mode",
    // The model and effort change: applied at once, told to the user afterwards on a card.
    "mcp__ppm-sessions__session_set_model",
    // MANAGER_SPEC_TOOLS (5)
    "mcp__ppm-sessions__manager_spec_status",
    "mcp__ppm-sessions__manager_spec_review",
    "mcp__ppm-sessions__manager_spec_task",
    "mcp__ppm-sessions__manager_spec_run",
    "mcp__ppm-sessions__manager_spec_setup",
    // MEMORY_WAIT_TOOLS (1)
    "mcp__ppm-sessions__memory_wait",
    // OVERNIGHT_TOOLS (1, ppm-rs only)
    "mcp__ppm-sessions__overnight_propose",
    // Signed papers (2, ppm-rs only): presenting a paper and recording a blind check change nothing by themselves.
    "mcp__ppm-sessions__paper_use",
    "mcp__ppm-sessions__blind_check_submit",
    // CLI replacements (3): listing extensions only reads; running or installing one asks the user on a card inside the
    // tool unless the chat runs in Bypass, as the `ppm ext` command it replaces asked through the shell's permission.
    "mcp__ppm-sessions__ext_list",
    "mcp__ppm-sessions__ext_run",
    "mcp__ppm-sessions__ext_install",
];

/// Tools on `ppm-sessions` that are served but not pre-approved: they change something without a card of their own
/// (a worktree and its branch, design files, a chat stopped or deleted), so outside Bypass Claude asks first, as it did
/// for the `ppm git worktree` / `ppm design create` / `ppm chat stop|delete` commands they replace. `git_worktree` is one
/// tool for listing and changing alike, so its listing asks too.
pub(crate) const CLAUDE_SESSION_TOOLS_ASKED_FIRST: [&str; 4] = [
    "mcp__ppm-sessions__git_worktree",
    "mcp__ppm-sessions__design_create",
    "mcp__ppm-sessions__session_stop",
    "mcp__ppm-sessions__session_delete",
];

/// Exact 10 `SPEC_TOOLS` on `ppm-specs` (pin `b22b8718`).
pub(crate) const CLAUDE_SPEC_TOOLS: [&str; 10] = [
    "mcp__ppm-specs__spec_status",
    "mcp__ppm-specs__spec_create",
    "mcp__ppm-specs__spec_submit",
    "mcp__ppm-specs__spec_open_design",
    "mcp__ppm-specs__task_start",
    "mcp__ppm-specs__task_done",
    "mcp__ppm-specs__task_red",
    "mcp__ppm-specs__task_green",
    "mcp__ppm-specs__suite_check",
    "mcp__ppm-specs__spec_run_sessions",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct AllowedToolsParams<'a> {
    pub is_bypass: bool,
    pub agent_teams: bool,
    pub design_policy: bool,
    pub design_check_tool: Option<&'a str>,
    pub assistant_policy: bool,
    pub extension_policy: bool,
}

/// Computes Claude CLI `--allowedTools` entries, matching `allowedToolsFor` branch by branch.
/// Precedence: `assistant_policy` > `extension_policy` > `design_policy` > `is_bypass` / default.
pub(crate) fn allowed_tools_for<'a>(p: AllowedToolsParams<'a>) -> Vec<&'a str> {
    if p.assistant_policy {
        return Vec::new();
    }
    if p.extension_policy {
        return vec![EXTENSION_MCP_TOOL_PATTERN];
    }
    if p.design_policy {
        return p.design_check_tool.into_iter().collect();
    }
    let mut out = Vec::with_capacity(
        READ_ONLY_TOOLS.len()
            + if p.is_bypass { WRITE_TOOLS.len() } else { 0 }
            + if p.is_bypass && p.agent_teams { TEAM_TOOLS.len() } else { 0 }
            + MCP_TOOLS.len(),
    );
    out.extend_from_slice(&READ_ONLY_TOOLS);
    if p.is_bypass {
        out.extend_from_slice(&WRITE_TOOLS);
        if p.agent_teams {
            out.extend_from_slice(&TEAM_TOOLS);
        }
    }
    out.extend_from_slice(&MCP_TOOLS);
    out
}

pub(crate) fn is_read_only_tool(tool_name: &str) -> bool {
    READ_ONLY_TOOLS.contains(&tool_name)
}

/// Exact port of `src/providers/claude-builtin-cron.ts::hiddenBuiltinCronTools` (pin `b22b8718`).
/// Returns all three built-in cron tools only when `ppm-sessions` is attached to the non-assistant
/// turn, `ai.hide_builtin_cron` is not explicitly `false`, and `session_schedule_create` is on.
pub(crate) fn hidden_builtin_cron_tools(
    ai: &serde_json::Value,
    schedule_tool_server_attached: bool,
) -> &'static [&'static str] {
    if !schedule_tool_server_attached || ai["hide_builtin_cron"] == false {
        return &[];
    }
    if crate::assistant::settings_entries::ppm_tool_on(ai, crate::collab::schedules::CREATE) {
        &CLAUDE_BUILTIN_CRON_TOOLS
    } else {
        &[]
    }
}

/// Exact port of `claude-agent-sdk.ts:1407-1410`: combines built-in cron hiding (only for
/// non-assistant chats with `ppm-sessions` attached) with Assistant edit tool restrictions.
pub(crate) fn disallowed_tools_for(
    ai: &serde_json::Value,
    session_collab_attached: bool,
    assistant_policy: bool,
    assistant_cfg: &serde_json::Value,
) -> Vec<&'static str> {
    let mut out = Vec::new();
    out.extend_from_slice(hidden_builtin_cron_tools(
        ai,
        session_collab_attached && !assistant_policy,
    ));
    if assistant_policy {
        out.extend(crate::assistant::persona::disallowed_tools(assistant_cfg));
    }
    out
}

/// Which PPM-owned MCP servers are attached to this Claude turn for `PreToolUse` pre-approval.
/// Always false for `extension_policy` (exhaustive policy) and for `assistant_policy` (evaluated
/// by `decide_assistant_claude` / `OWN_MCP_TOOLS` so non-Assistant `ppm-sessions` tools cannot slip
/// through).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct AttachedPpmMcp {
    pub design_check: bool,
    pub tab_tools: bool,
    pub db_tools: bool,
    pub session_collab: bool,
    pub spec_tools: bool,
}

/// Whether `tool_name` is an exact PPM-owned MCP tool pre-approved in `PreToolUse` before falling
/// through to policy/remembered-approval/approval-card evaluation.
pub(crate) fn is_preapproved_ppm_mcp_tool(tool_name: &str, attached: AttachedPpmMcp) -> bool {
    (attached.design_check && tool_name == CLAUDE_DESIGN_CHECK_TOOL)
        || (attached.tab_tools && CLAUDE_TAB_TOOLS.contains(&tool_name))
        || (attached.db_tools && CLAUDE_DB_TOOLS.contains(&tool_name))
        // A tool that must ask first stays out even if it is ever listed as pre-approved by mistake.
        || (attached.session_collab
            && CLAUDE_SESSION_COLLAB_TOOLS.contains(&tool_name)
            && !CLAUDE_SESSION_TOOLS_ASKED_FIRST.contains(&tool_name))
        || (attached.spec_tools && CLAUDE_SPEC_TOOLS.contains(&tool_name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn allowed_tools_for_matches_ts_every_branch_and_precedence() {
        // 1. Assistant policy always returns empty regardless of other flags.
        assert!(allowed_tools_for(AllowedToolsParams {
            is_bypass: true,
            agent_teams: true,
            design_policy: true,
            design_check_tool: Some(CLAUDE_DESIGN_CHECK_TOOL),
            assistant_policy: true,
            extension_policy: true,
        })
        .is_empty());

        // 2. Extension policy returns only `mcp__ppm-ext__*` (beats design & bypass).
        assert_eq!(
            allowed_tools_for(AllowedToolsParams {
                is_bypass: true,
                agent_teams: true,
                design_policy: true,
                design_check_tool: Some(CLAUDE_DESIGN_CHECK_TOOL),
                assistant_policy: false,
                extension_policy: true,
            }),
            vec!["mcp__ppm-ext__*"]
        );

        // 3. Design policy returns only design_check_tool when present, else empty.
        assert_eq!(
            allowed_tools_for(AllowedToolsParams {
                is_bypass: true,
                agent_teams: true,
                design_policy: true,
                design_check_tool: Some(CLAUDE_DESIGN_CHECK_TOOL),
                assistant_policy: false,
                extension_policy: false,
            }),
            vec![CLAUDE_DESIGN_CHECK_TOOL]
        );
        assert!(allowed_tools_for(AllowedToolsParams {
            is_bypass: true,
            agent_teams: true,
            design_policy: true,
            design_check_tool: None,
            assistant_policy: false,
            extension_policy: false,
        })
        .is_empty());

        // 4. Default / non-bypass returns READ_ONLY_TOOLS + ["mcp__*"] (even if agent_teams is true).
        let expected_default = vec![
            "Read", "Glob", "Grep", "WebSearch", "WebFetch", "ToolSearch", "mcp__*",
        ];
        assert_eq!(
            allowed_tools_for(AllowedToolsParams {
                is_bypass: false,
                agent_teams: false,
                ..Default::default()
            }),
            expected_default
        );
        assert_eq!(
            allowed_tools_for(AllowedToolsParams {
                is_bypass: false,
                agent_teams: true,
                ..Default::default()
            }),
            expected_default
        );

        // 5. Bypass without agent_teams returns READ_ONLY + WRITE + ["mcp__*"].
        assert_eq!(
            allowed_tools_for(AllowedToolsParams {
                is_bypass: true,
                agent_teams: false,
                ..Default::default()
            }),
            vec![
                "Read",
                "Glob",
                "Grep",
                "WebSearch",
                "WebFetch",
                "ToolSearch",
                "Write",
                "Edit",
                "Bash",
                "Agent",
                "Skill",
                "TodoWrite",
                "AskUserQuestion",
                "mcp__*",
            ]
        );

        // 6. Bypass with agent_teams returns READ_ONLY + WRITE + TEAM + ["mcp__*"].
        assert_eq!(
            allowed_tools_for(AllowedToolsParams {
                is_bypass: true,
                agent_teams: true,
                ..Default::default()
            }),
            vec![
                "Read",
                "Glob",
                "Grep",
                "WebSearch",
                "WebFetch",
                "ToolSearch",
                "Write",
                "Edit",
                "Bash",
                "Agent",
                "Skill",
                "TodoWrite",
                "AskUserQuestion",
                "TeamCreate",
                "TeamDelete",
                "SendMessage",
                "TaskCreate",
                "TaskUpdate",
                "TaskList",
                "TaskGet",
                "mcp__*",
            ]
        );
    }

    #[test]
    fn preapproved_ppm_mcp_is_exact_server_scoped_and_excludes_browser_and_external_tools() {
        let all = AttachedPpmMcp {
            design_check: true,
            tab_tools: true,
            db_tools: true,
            session_collab: true,
            spec_tools: true,
        };
        let none = AttachedPpmMcp::default();

        // Attached exact tools are allowed; unattached are refused.
        for tool in [
            CLAUDE_DESIGN_CHECK_TOOL,
            "mcp__ppm-tabs__memory_search",
            "mcp__ppm-db__db_query",
            "mcp__ppm-db__db_execute",
            "mcp__ppm-sessions__report_to_assistant",
            "mcp__ppm-sessions__session_schedule_create",
            "mcp__ppm-specs__spec_status",
        ] {
            assert!(is_preapproved_ppm_mcp_tool(tool, all), "expected allow for {tool}");
            assert!(!is_preapproved_ppm_mcp_tool(tool, none), "expected deny when unattached for {tool}");
        }

        // Browser tools on ppm-tabs, external MCP tools, and spoofed prefixes are NEVER pre-approved.
        for blocked in [
            "mcp__ppm-tabs__browser_open",
            "mcp__ppm-tabs__browser_snapshot",
            "mcp__ppm-tabs__browser_click",
            "mcp__ppm-tabs__browser_type",
            "mcp__fixture__echo",
            "mcp__ppm-ext__sample_tool",
            "mcp__ppm-assistant__projects_list",
            "mcp__ppm-tabs___spoof",
            "mcp__ppm-sessions___spoof",
            "mcp__ppm-db___spoof",
            "mcp__ppm-specs___spoof",
            "Bash",
            "Write",
        ] {
            assert!(
                !is_preapproved_ppm_mcp_tool(blocked, all),
                "must NEVER pre-approve {blocked}"
            );
        }

        // Tools that change something without a card of their own are not pre-approved: Claude asks outside Bypass.
        // Listing extensions only reads, and running or installing one asks on the tool's own card.
        for asked in ["git_worktree", "design_create", "session_stop", "session_delete"] {
            let tool = format!("mcp__ppm-sessions__{asked}");
            assert!(!is_preapproved_ppm_mcp_tool(&tool, all), "{tool} must ask first");
        }
        for tool in ["mcp__ppm-sessions__ext_list", "mcp__ppm-sessions__ext_run", "mcp__ppm-sessions__ext_install"] {
            assert!(is_preapproved_ppm_mcp_tool(tool, all), "{tool}");
        }

        // Server-scoped isolation: attaching only design_check must not allow tab/db/sessions/specs.
        let design_only = AttachedPpmMcp { design_check: true, ..Default::default() };
        assert!(is_preapproved_ppm_mcp_tool(CLAUDE_DESIGN_CHECK_TOOL, design_only));
        assert!(!is_preapproved_ppm_mcp_tool("mcp__ppm-tabs__open_file", design_only));
        assert!(!is_preapproved_ppm_mcp_tool("mcp__ppm-sessions__report_to_assistant", design_only));
    }

    #[test]
    fn served_ppm_mcp_tool_definitions_match_preapproved_lists() {
        let check_json = |raw: &str, prefix: &str, list: &[&str]| {
            let defs: Vec<Value> = serde_json::from_str(raw).expect("valid tools.json");
            for d in defs {
                let name = d["name"].as_str().expect("tool name");
                let full = format!("{prefix}{name}");
                assert!(
                    list.contains(&full.as_str()) || CLAUDE_SESSION_TOOLS_ASKED_FIRST.contains(&full.as_str()),
                    "served tool `{full}` is neither pre-approved nor listed as asked first"
                );
            }
        };
        // Every tool listed as asked first is a served one, and never also pre-approved.
        let served: Vec<Value> = serde_json::from_str(include_str!("../collab/tools.json")).unwrap();
        for tool in CLAUDE_SESSION_TOOLS_ASKED_FIRST {
            let name = tool.trim_start_matches("mcp__ppm-sessions__");
            assert!(served.iter().any(|d| d["name"] == name), "{tool} is not served");
            assert!(!CLAUDE_SESSION_COLLAB_TOOLS.contains(&tool), "{tool} is both");
        }
        check_json(include_str!("../tab_tools/tools.json"), "mcp__ppm-tabs__", &CLAUDE_TAB_TOOLS);
        check_json(include_str!("../database/mcp/tools.json"), "mcp__ppm-db__", &CLAUDE_DB_TOOLS);
        check_json(include_str!("../collab/tools.json"), "mcp__ppm-sessions__", &CLAUDE_SESSION_COLLAB_TOOLS);
        check_json(include_str!("../specs/mcp-tools.json"), "mcp__ppm-specs__", &CLAUDE_SPEC_TOOLS);
    }

    #[test]
    fn hard_limits_on_browser_and_dangerous_tools_remain_non_rememberable() {
        // Allowing PPM's own MCP tools must never weaken remembered-approval denylists.
        assert!(super::super::remembered_approvals::approval_pattern_for(
            &super::super::remembered_approvals::ApprovalRequestShape {
                tool: "mcp__ppm-tabs__browser_open",
                input: &serde_json::json!({"url": "https://example.com"}),
                project_path: "/tmp/proj",
                hard_limits: &[],
            }
        )
        .is_none());
        assert!(super::super::remembered_approvals::approval_pattern_for(
            &super::super::remembered_approvals::ApprovalRequestShape {
                tool: "Bash",
                input: &serde_json::json!({"command": "rm -rf /tmp/x"}),
                project_path: "/tmp/proj",
                hard_limits: &[],
            }
        )
        .is_none());
    }

    #[test]
    fn hidden_builtin_cron_tools_matches_ts_every_case() {
        let on = serde_json::json!({"ppm_tools": {"session_schedule_create": true}});
        let on_explicit = serde_json::json!({
            "ppm_tools": {"session_schedule_create": true},
            "hide_builtin_cron": true
        });
        let on_disabled = serde_json::json!({
            "ppm_tools": {"session_schedule_create": true},
            "hide_builtin_cron": false
        });
        let off = serde_json::json!({"ppm_tools": {"session_schedule_create": false}});
        let sibling_on = serde_json::json!({"ppm_tools": {"session_schedule_list": true}});
        let other_group_on = serde_json::json!({
            "ppm_tools": {"create_session": true, "search_sessions": true, "session_schedule_propose_script": true}
        });

        assert_eq!(hidden_builtin_cron_tools(&on, true), &["CronCreate", "CronList", "CronDelete"]);
        assert_eq!(hidden_builtin_cron_tools(&on_explicit, true), &["CronCreate", "CronList", "CronDelete"]);
        assert!(hidden_builtin_cron_tools(&on_disabled, true).is_empty());
        assert!(hidden_builtin_cron_tools(&on, false).is_empty());
        assert!(hidden_builtin_cron_tools(&off, true).is_empty());
        // Sibling in the same intro group (`session-schedules-2026-11`) turns `session_schedule_create` on.
        assert_eq!(hidden_builtin_cron_tools(&sibling_on, true), &["CronCreate", "CronList", "CronDelete"]);
        // Unanswered intro group and unrelated groups leave `session_schedule_create` off.
        assert!(hidden_builtin_cron_tools(&serde_json::json!({}), true).is_empty());
        assert!(hidden_builtin_cron_tools(&other_group_on, true).is_empty());
        // ScheduleWakeup is never hidden so `/loop` keeps working.
        assert!(!hidden_builtin_cron_tools(&on, true).contains(&"ScheduleWakeup"));

        // Assistant policy never hides cron tools even if caller passes session_collab_attached=true;
        // it still applies assistant edit restrictions when act_on_own is false.
        let asst_ask = serde_json::json!({"permission_mode": "ask", "act_on_own": false});
        let asst_disallowed = disallowed_tools_for(&on, true, true, &asst_ask);
        assert!(!asst_disallowed.contains(&"CronCreate"));
        assert!(asst_disallowed.contains(&"Edit"));
        assert!(disallowed_tools_for(&on, true, true, &serde_json::json!({"act_on_own": true})).is_empty());
        assert_eq!(
            disallowed_tools_for(&on, true, false, &Value::Null),
            vec!["CronCreate", "CronList", "CronDelete"]
        );
    }
}
