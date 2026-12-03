//! One tool call as Smart approvals judge it, whichever provider asked.
//! Exact port of `src/services/smart-approval/smart-call.ts` (TS `76b70b9d1`).

use super::js_re::DOT;
use regex::Regex;
use serde_json::{Map, Value};
use std::{collections::HashSet, sync::LazyLock};

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SmartCall {
    Shell {
        tool: String,
        command: String,
        cwd: Option<String>,
    },
    Edit {
        tool: String,
        paths: Vec<String>,
    },
    Tool {
        tool: String,
        input: Map<String, Value>,
    },
}

impl SmartCall {
    pub(crate) fn tool(&self) -> &str {
        match self {
            Self::Shell { tool, .. } | Self::Edit { tool, .. } | Self::Tool { tool, .. } => tool,
        }
    }
}

static PPM_SERVERS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        "ppm-sessions",
        "ppm_sessions",
        "ppm-tabs",
        "ppm_tabs",
        "ppm-db",
        "ppm_db",
        "ppm-assistant",
        "ppm_assistant",
        "ppm-design",
        "ppm_design",
        "ppm-specs",
        "ppm_specs",
    ])
});

pub(crate) fn claude_smart_call(tool: &str, input: &Value, cwd: Option<&str>) -> SmartCall {
    let args = input.as_object().cloned().unwrap_or_default();
    if matches!(tool, "Bash" | "PowerShell") {
        let command = args
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let dir = cwd
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                args.get("cwd")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            });
        return SmartCall::Shell {
            tool: tool.to_owned(),
            command,
            cwd: dir,
        };
    }
    if tool == "Edit" {
        if let Some(files) = args.get("files").and_then(Value::as_array) {
            let paths = files
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            return SmartCall::Edit {
                tool: tool.to_owned(),
                paths,
            };
        }
    }
    if matches!(tool, "Edit" | "Write" | "MultiEdit" | "NotebookEdit") {
        let path = args
            .get("file_path")
            .and_then(Value::as_str)
            .or_else(|| args.get("notebook_path").and_then(Value::as_str))
            .unwrap_or("");
        let paths = if path.is_empty() {
            Vec::new()
        } else {
            vec![path.to_owned()]
        };
        return SmartCall::Edit {
            tool: tool.to_owned(),
            paths,
        };
    }
    SmartCall::Tool {
        tool: tool.to_owned(),
        input: args,
    }
}

/// `mcp__server__tool` → its parts (Claude); `server:tool` (Codex) the same; `None` for a built-in.
pub(crate) fn mcp_parts(tool: &str) -> Option<(String, String)> {
    static CLAUDE_MCP: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r"^mcp__({DOT}+?)__({DOT}+)$")).unwrap());
    static CODEX_MCP: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^([A-Za-z0-9_.-]+):([A-Za-z0-9_.-]+)$").unwrap());
    if let Some(c) = CLAUDE_MCP.captures(tool) {
        return Some((c[1].to_owned(), c[2].to_owned()));
    }
    CODEX_MCP
        .captures(tool)
        .map(|c| (c[1].to_owned(), c[2].to_owned()))
}

pub(crate) fn is_ppm_server(server: Option<&str>) -> bool {
    server.is_some_and(|s| PPM_SERVERS.contains(s))
}

/// The text a rule may search: the command, the paths, or the input as JSON.
pub(crate) fn call_text(call: &SmartCall) -> String {
    match call {
        SmartCall::Shell { command, .. } => command.clone(),
        SmartCall::Edit { paths, .. } => paths.join("\n"),
        SmartCall::Tool { input, .. } => Value::Object(input.clone()).to_string(),
    }
}
