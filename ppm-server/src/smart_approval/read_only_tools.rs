//! Curated list of built-in and MCP tools that only read or show information.
//! Exact port of `src/services/smart-approval/read-only-tools.ts` (TS `76b70b9d1`).

use super::smart_call::{is_ppm_server, mcp_parts};
use regex::Regex;
use std::{collections::HashSet, sync::LazyLock};

pub(crate) static READ_ONLY_BUILTINS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        "Read",
        "Glob",
        "Grep",
        "LS",
        "NotebookRead",
        "WebSearch",
        "WebFetch",
        "ToolSearch",
        "TodoWrite",
        "TodoRead",
        "BashOutput",
        "TaskOutput",
        "ListMcpResourcesTool",
        "ReadMcpResourceTool",
        "Agent",
        "Task",
        "Skill",
        "TaskCreate",
        "TaskUpdate",
        "TaskList",
        "TaskGet",
        "SendMessage",
    ])
});

static PLAYWRIGHT_READS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        "browser_snapshot",
        "browser_take_screenshot",
        "browser_wait_for",
        "browser_console_messages",
        "browser_network_requests",
        "browser_network_request",
        "browser_find",
    ])
});

static DEVTOOLS_READS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        "take_snapshot",
        "take_screenshot",
        "wait_for",
        "list_console_messages",
        "get_console_message",
        "list_network_requests",
        "get_network_request",
        "list_pages",
        "performance_analyze_insight",
        "get_css_styles",
    ])
});

static PPM_READS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        "session_status",
        "search_sessions",
        "list_session_turns",
        "read_session_turns",
        "read_terminal",
        "ppm_task_list",
        "ppm_task_get",
        "ppm_task_project",
        "session_schedule_list",
        "work_notes_read",
        "db_query",
        "find_references",
    ])
});

pub(crate) fn is_read_only_tool(tool: &str) -> bool {
    if READ_ONLY_BUILTINS.contains(tool) {
        return true;
    }
    let Some((server, name)) = mcp_parts(tool) else {
        return false;
    };
    let lower = server.to_lowercase();
    if lower.contains("playwright") {
        return PLAYWRIGHT_READS.contains(name.as_str());
    }
    static DEVTOOLS_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"chrome[-_]?devtools|devtools").unwrap());
    if DEVTOOLS_RE.is_match(&lower) {
        return DEVTOOLS_READS.contains(name.as_str());
    }
    if is_ppm_server(Some(&server)) {
        return PPM_READS.contains(name.as_str());
    }
    false
}
