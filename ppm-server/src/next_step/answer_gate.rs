//! Whether the running turn has written its answer since its last real piece of work (ppm/191).
//!
//! The next-step box's question points at the answer above it ("Send this draft to Alden?"). A turn once ended with a
//! thinking block, no text after its last tool call and a box asking about a draft nobody had written, so the person
//! saw buttons for a message they could not read. `next_step` therefore refuses a box until the turn's own words, as
//! normal text, come after its last real tool call; the AI is told to write them and call again.
//!
//! Read from the chat's lifecycle events, so it is the same for Claude, Codex and Antigravity: top-level `text` (thinking
//! is another event type and never counts), top-level `tool_use`, `turn_started`. A subagent's events (`parentToolUseId`)
//! are not the turn's own words. A turn nobody saw start (the service came up mid-turn, an internal turn that sends no
//! lifecycle events) is not judged: a wrong refusal costs the person a repeated answer, a missed one only the old
//! behaviour.
use serde_json::Value;
use std::collections::HashMap;

/// Tools whose call only records or notifies and reports nothing the answer must describe, and which an AI routinely
/// calls after answering. Using one after the answer does not make the answer stale; any other tool (a build, a search,
/// a Slack read…) does. Tools that read (memory_read/search, journal_read, work_stats, task lists, session_status) are
/// not here: what they return can be the content the answer is about. Compared by bare name, so
/// `mcp__ppm-tabs__journal_append`, `ppm_tabs:journal_append` and `journal_append` are the same tool.
const BOOKKEEPING_TOOLS: &[&str] = &[
    // This box, and loading its schema.
    "next_step",
    "ToolSearch",
    // The notebook and the journal.
    "memory_write",
    "memory_forget",
    "journal_append",
    "journal_write_section",
    // Task lists: Claude's own to-do tools and PPM Tasks.
    "TodoWrite",
    "TaskCreate",
    "TaskUpdate",
    "ppm_task_create",
    "ppm_task_update",
    "ppm_task_close",
    "ppm_task_reorder",
    "ppm_task_undo",
    "ppm_task_project_update",
    // Telling other chats.
    "report_to_assistant",
    "send_to_session",
];

/// The tool's own name, whatever the provider wraps around it: `mcp__ppm-tabs__journal_append` (Claude),
/// `ppm_tabs:journal_append`, `mcp_ppm-tabs_journal_append` (Antigravity, the server has no underscore) or bare.
fn bare_tool_name(tool: &str) -> &str {
    let name = tool.rsplit(':').next().unwrap_or(tool);
    let name = name.rsplit("__").next().unwrap_or(name);
    match name.strip_prefix("mcp_").and_then(|rest| rest.split_once('_')) {
        Some((_, tool)) => tool,
        None => name,
    }
}

/// A value Antigravity passes as a JSON string (`"\"memory_read\""`), unquoted.
fn unquoted(s: &str) -> &str {
    s.trim().trim_matches('"')
}

/// The tool a `tool_use` event calls. Two providers wrap MCP calls in a generic tool: Codex reports every one as
/// `tool: "MCP"` with the name in `input.tool` (`chat/codex_events.rs`), Antigravity may report `call_mcp_tool` with the
/// name in `input.ToolName` (`antigravity/history.rs`). A wrapper with no name is no known tool.
fn called_tool(event: &Value) -> Option<&str> {
    match event["tool"].as_str()? {
        "MCP" => event["input"]["tool"].as_str(),
        "call_mcp_tool" => event["input"]["ToolName"].as_str().map(unquoted),
        tool => Some(tool),
    }
}

fn is_bookkeeping(tool: &str) -> bool {
    // This box's own call must never count as work whatever name a provider gives it: the refusal would be permanent.
    tool.ends_with("next_step") || BOOKKEEPING_TOOLS.contains(&bare_tool_name(tool))
}

fn top_level(event: &Value) -> bool {
    let parent = &event["parentToolUseId"];
    parent.is_null() || *parent == false || *parent == ""
}

#[derive(Default)]
pub(super) struct AnswerGate {
    /// Per chat with a running turn it saw start: whether top-level text has come since the last real tool call.
    answered: HashMap<String, bool>,
}

impl AnswerGate {
    pub(super) fn event(&mut self, session_id: &str, event: &Value) {
        match event["type"].as_str() {
            Some("turn_started") => {
                self.answered.insert(session_id.to_owned(), false);
            }
            Some("text") if top_level(event) && event["content"].as_str().is_some_and(|c| !c.trim().is_empty()) => {
                if let Some(answered) = self.answered.get_mut(session_id) {
                    *answered = true;
                }
            }
            Some("tool_use") if top_level(event) => {
                let bookkeeping = called_tool(event).is_some_and(is_bookkeeping);
                if !bookkeeping {
                    if let Some(answered) = self.answered.get_mut(session_id) {
                        *answered = false;
                    }
                }
            }
            _ => {}
        }
    }

    /// `false` only when the chat's running turn is known and has written nothing since its last real tool call.
    pub(super) fn answered(&self, session_id: &str) -> bool {
        self.answered.get(session_id).copied().unwrap_or(true)
    }

    pub(super) fn turn_ended(&mut self, session_id: &str) {
        self.answered.remove(session_id);
    }

    pub(super) fn rename(&mut self, old_id: &str, new_id: &str) {
        if let Some(v) = self.answered.remove(old_id) {
            self.answered.insert(new_id.to_owned(), v);
        }
    }
}
