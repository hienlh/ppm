//! The last few exchanges of every live chat, kept from the chat's own event stream so a suggestion never reads a
//! transcript (TS `suggestion-context-buffer.ts`). Every provider's events reach the lifecycle bus in the same shape,
//! which is what makes this provider-agnostic.
//!
//! Kept per exchange: what the person typed (PPM's own blocks and voice markers taken out) and the assistant's top-level
//! text. Never kept: tool calls, tool output, thinking, a subagent's text (`parentToolUseId`). A vault tool call in the
//! turn is remembered as a flag only.
use super::prompt::Exchange;
use super::{utf16_len, utf16_tail};
use serde_json::Value;
use std::collections::HashMap;

/// Exchanges kept per chat: the largest `context_turns` setting.
pub(crate) const MAX_KEPT_EXCHANGES: usize = 6;
/// Characters kept of one side of an exchange while it is being written.
const MAX_SIDE_CHARS: usize = 24_000;
/// A chat nobody touched for this long is forgotten.
const IDLE_FORGET_MS: i64 = 2 * 60 * 60_000;
const MAX_SESSIONS: usize = 500;

#[derive(Default)]
struct OpenTurn {
    user: Vec<String>,
    assistant: String,
    /// The newest message came from a socket but no person wrote it (a script schedule).
    machine_sent: bool,
    used_vault: bool,
}

struct SessionContext {
    done: Vec<Exchange>,
    open: Option<OpenTurn>,
    touched: i64,
}

/// What a turn's end hands back: the history, and how the turn's newest message was sent.
#[derive(Clone, Debug, Default)]
pub(crate) struct ClosedTurn {
    pub exchanges: Vec<Exchange>,
    pub machine_sent: bool,
    pub used_vault: bool,
}

/// `mcp__ppm-sessions__vault_read` (Claude) or `ppm_sessions:vault_read` (Codex) or the bare name.
fn vault_tool_name(tool: &Value) -> bool {
    let Some(tool) = tool.as_str() else { return false };
    let bare = tool.rsplit(':').next().unwrap_or(tool);
    let bare = bare.rsplit("__").next().unwrap_or(bare);
    crate::vault::tools::VAULT_TOOLS.contains(&bare)
}

/// What the person typed, as words: no PPM block (reply quote, turn links), no voice marker (TS `personText`).
pub(crate) fn person_text(text: &str) -> String {
    let body = crate::chat::rollout::strip_message_blocks(text);
    crate::basic::appearance::js_trim(&crate::speech::voice_hints::voice_plain_text(&body)).to_owned()
}

fn capped(s: String) -> String {
    if utf16_len(&s) > MAX_SIDE_CHARS {
        utf16_tail(&s, MAX_SIDE_CHARS).to_owned()
    } else {
        s
    }
}

pub(crate) struct Buffer {
    sessions: HashMap<String, SessionContext>,
}

impl Buffer {
    pub(crate) fn new() -> Self {
        Buffer { sessions: HashMap::new() }
    }

    fn get(&mut self, session_id: &str, now: i64) -> &mut SessionContext {
        if !self.sessions.contains_key(session_id) {
            self.sessions.insert(session_id.to_owned(), SessionContext { done: Vec::new(), open: None, touched: now });
            if self.sessions.len() > MAX_SESSIONS {
                self.forget_idle(now, true);
            }
        }
        let s = self.sessions.entry(session_id.to_owned()).or_insert_with(|| SessionContext { done: Vec::new(), open: None, touched: now });
        s.touched = now;
        s
    }

    pub(crate) fn user_message(&mut self, session_id: &str, text: &str, machine_sent: bool, now: i64) {
        let words = person_text(text);
        let s = self.get(session_id, now);
        let open = s.open.get_or_insert_with(OpenTurn::default);
        // A message typed into a running turn joins it; the newest sender decides whose turn it is.
        if !words.is_empty() {
            open.user.push(capped(words));
            while open.user.len() > 1 && open.user.iter().map(|u| utf16_len(u)).sum::<usize>() > MAX_SIDE_CHARS {
                open.user.remove(0);
            }
        }
        open.machine_sent = machine_sent;
    }

    /// One event the chat sent its browsers. Only top-level text and tool names are looked at.
    pub(crate) fn stream_event(&mut self, session_id: &str, event: &Value, now: i64) {
        match event["type"].as_str() {
            Some("text") => {
                let parent = &event["parentToolUseId"];
                if !(parent.is_null() || parent == false || parent == "") {
                    return;
                }
                let Some(content) = event["content"].as_str() else { return };
                let open = self.get(session_id, now).open.get_or_insert_with(OpenTurn::default);
                open.assistant = capped(format!("{}{content}", open.assistant));
            }
            Some("tool_use") if vault_tool_name(&event["tool"]) => {
                self.get(session_id, now).open.get_or_insert_with(OpenTurn::default).used_vault = true;
            }
            _ => {}
        }
    }

    /// The turn ended: its exchange joins the history, which is handed back with how it was sent.
    pub(crate) fn close_turn(&mut self, session_id: &str, now: i64) -> ClosedTurn {
        let s = self.get(session_id, now);
        let open = s.open.take();
        // A turn that read the vault is never kept as context: its answer may repeat a value in a form the scrubber does
        // not recognise, and later turns would otherwise send it to the model.
        if let Some(o) = &open {
            let assistant = crate::basic::appearance::js_trim(&o.assistant);
            if !o.used_vault && (!o.user.is_empty() || !assistant.is_empty()) {
                s.done.push(Exchange { user: o.user.join("\n\n"), assistant: assistant.to_owned() });
                if s.done.len() > MAX_KEPT_EXCHANGES {
                    let extra = s.done.len() - MAX_KEPT_EXCHANGES;
                    s.done.drain(..extra);
                }
            }
        }
        ClosedTurn {
            exchanges: s.done.clone(),
            machine_sent: open.as_ref().is_some_and(|o| o.machine_sent),
            used_vault: open.as_ref().is_some_and(|o| o.used_vault),
        }
    }

    pub(crate) fn rename(&mut self, old_id: &str, new_id: &str) {
        if let Some(s) = self.sessions.remove(old_id) {
            self.sessions.insert(new_id.to_owned(), s);
        }
    }

    /// Drops chats idle past the limit (and, when `force`, the oldest until under the cap).
    pub(crate) fn forget_idle(&mut self, now: i64, force: bool) {
        let cutoff = now - IDLE_FORGET_MS;
        self.sessions.retain(|_, s| s.touched >= cutoff);
        if !force || self.sessions.len() <= MAX_SESSIONS {
            return;
        }
        let mut oldest: Vec<(String, i64)> = self.sessions.iter().map(|(id, s)| (id.clone(), s.touched)).collect();
        oldest.sort_by_key(|(_, t)| *t);
        let extra = self.sessions.len() - MAX_SESSIONS;
        for (id, _) in oldest.into_iter().take(extra) {
            self.sessions.remove(&id);
        }
    }

    #[cfg(test)]
    pub(crate) fn size(&self) -> usize {
        self.sessions.len()
    }
}
