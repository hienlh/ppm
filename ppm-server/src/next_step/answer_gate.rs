//! Whether a turn that asked for a next-step box may show it, judged when the turn ends (ppm/191, ppm/315).
//!
//! The box's question points at the answer above it ("Send this draft to Alden?"). A turn once ended with a thinking
//! block, no text after its last tool call and a box asking about a draft nobody had written, so the person saw buttons
//! for a message they could not read. A box is therefore shown only under the turn's own words.
//!
//! The call itself is never refused for want of an answer: what a Claude model writes right before a tool call mostly
//! arrives as a thinking block (from the API; neither the CLI nor PPM changes it), so "answer first, then call" failed
//! three times out of five. The box is held instead, the AI writes its answer after the call, and the end of the turn
//! decides. The turn must have
//! - called `next_step` itself: the HTTP call names only the chat, so a subagent's call would count otherwise;
//! - done no real work after that call, which can make the question out of date ("Commit it?", then it committed);
//! - written normal text since its last real work, before the call or after it.
//!
//! Read from the chat's lifecycle events, so it is the same for Claude, Codex and Antigravity: top-level `text` (thinking
//! is another event type and never counts) and top-level `tool_use`, in the order they happened. A subagent's events
//! (`parentToolUseId`) are not the turn's own words or work. What was not seen counts as not there: a wrong drop costs a
//! box, while the answer and the tool's card stay in the chat.
use super::service::Skip;
use serde_json::Value;
use std::collections::HashMap;

/// Tools whose call only records or notifies and reports nothing the answer must describe, and which an AI routinely
/// calls after answering. Using one after the answer does not make the answer stale; any other tool (a build, a search,
/// a Slack read…) does. Tools that read (memory_read/search, journal_read, work_stats, task lists, session_status) are
/// not here: what they return can be the content the answer is about. Compared by bare name, so
/// `mcp__ppm-tabs__journal_append`, `ppm_tabs:journal_append` and `journal_append` are the same tool.
const BOOKKEEPING_TOOLS: &[&str] = &[
    // Loading a tool's schema, this box's among them (its own call is `is_next_step`).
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

/// This box's own call, whatever name a provider gives it.
fn is_next_step(tool: &str) -> bool {
    tool.ends_with(super::TOOL)
}

fn is_bookkeeping(tool: &str) -> bool {
    BOOKKEEPING_TOOLS.contains(&bare_tool_name(tool))
}

fn top_level(event: &Value) -> bool {
    let parent = &event["parentToolUseId"];
    parent.is_null() || *parent == false || *parent == ""
}

/// What the running turn has done since it started, or since the person's newest message.
#[derive(Clone, Copy, Default)]
struct Turn {
    /// Top-level text has come since the last real tool call.
    answered: bool,
    /// The turn itself called `next_step`, and no subagent has since.
    asked: bool,
    /// A real tool ran after the last `next_step` call.
    worked_after: bool,
}

/// Per chat; a chat that is not here has shown nothing yet.
#[derive(Default)]
pub(super) struct AnswerGate {
    turns: HashMap<String, Turn>,
}

impl AnswerGate {
    pub(super) fn event(&mut self, session_id: &str, event: &Value) {
        match event["type"].as_str() {
            Some("turn_started") => self.forget(session_id),
            Some("text") if top_level(event) && event["content"].as_str().is_some_and(|c| !c.trim().is_empty()) => {
                self.turn(session_id).answered = true;
            }
            Some("tool_use") => {
                let tool = called_tool(event);
                let own_call = tool.is_some_and(is_next_step);
                if !top_level(event) {
                    // Its box took the place of the turn's own.
                    if own_call {
                        self.turn(session_id).asked = false;
                    }
                } else if own_call {
                    let turn = self.turn(session_id);
                    turn.asked = true;
                    turn.worked_after = false;
                } else if !tool.is_some_and(is_bookkeeping) {
                    let turn = self.turn(session_id);
                    turn.answered = false;
                    turn.worked_after = true;
                }
            }
            _ => {}
        }
    }

    fn turn(&mut self, session_id: &str) -> &mut Turn {
        self.turns.entry(session_id.to_owned()).or_default()
    }

    /// Whether the person can read words of the running turn written since its last real work.
    pub(super) fn answered(&self, session_id: &str) -> bool {
        self.turns.get(session_id).is_some_and(|t| t.answered)
    }

    /// The turn ended: whether a box it asked for may be shown. The next turn starts from nothing.
    pub(super) fn close(&mut self, session_id: &str) -> Result<(), Skip> {
        let turn = self.turns.remove(session_id).unwrap_or_default();
        if !turn.asked {
            Err(Skip::NotAsked)
        } else if turn.worked_after {
            Err(Skip::WorkedAfter)
        } else if !turn.answered {
            Err(Skip::NoAnswer)
        } else {
            Ok(())
        }
    }

    /// A new turn, or a message of the person's: the words above it are no answer to it.
    pub(super) fn forget(&mut self, session_id: &str) {
        self.turns.remove(session_id);
    }

    pub(super) fn forget_all(&mut self) {
        self.turns.clear();
    }

    pub(super) fn rename(&mut self, old_id: &str, new_id: &str) {
        if let Some(turn) = self.turns.remove(old_id) {
            self.turns.insert(new_id.to_owned(), turn);
        }
    }
}
