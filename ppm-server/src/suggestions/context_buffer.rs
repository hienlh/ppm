//! The last few exchanges of every live chat, kept from the chat's own lifecycle events so a suggestion never reads a
//! transcript (TS `suggestion-context-buffer.ts`). Every provider's events reach the lifecycle bus in the same
//! normalised shape, which is what makes this provider-agnostic.
//!
//! Kept per exchange: what the person typed (PPM's own blocks and voice markers taken out) and the assistant's top-level
//! text. Never kept: tool calls, tool output, thinking, a subagent's text (`parentToolUseId`). A vault tool call in the
//! turn is remembered as a flag only.
use super::prompt::{js_len, js_slice, Exchange};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;

/// Exchanges kept per chat: the largest `context_turns` setting.
pub const MAX_KEPT_EXCHANGES: usize = 6;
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

#[derive(Clone, Debug, Default)]
pub struct ClosedTurn {
    pub exchanges: Vec<Exchange>,
    pub machine_sent: bool,
    pub used_vault: bool,
}

/// `mcp__ppm-sessions__vault_read` (Claude) or `ppm_sessions:vault_read` (Codex) or the bare name.
fn vault_tool_name(tool: &str) -> bool {
    // The last piece of `tool.split(/__|:/)`, scanned left to right as JavaScript splits.
    let b = tool.as_bytes();
    let (mut i, mut last) = (0, 0);
    while i < b.len() {
        if b[i] == b':' {
            i += 1;
            last = i;
        } else if b[i] == b'_' && b.get(i + 1) == Some(&b'_') {
            i += 2;
            last = i;
        } else {
            i += 1;
        }
    }
    crate::vault::tools::is_vault_tool(&tool[last..])
}

/// What the person typed, as words: no PPM block (reply quote, turn links), no voice marker.
pub fn person_text(text: &str) -> String {
    let words = crate::speech::voice_hints::voice_plain_text(&crate::chat::rollout::strip_message_blocks(text));
    crate::basic::appearance::js_trim(&words).to_owned()
}

fn capped(s: String) -> String {
    let len = js_len(&s);
    if len > MAX_SIDE_CHARS {
        js_slice(&s, len - MAX_SIDE_CHARS, len)
    } else {
        s
    }
}

pub struct ContextBuffer {
    sessions: HashMap<String, SessionContext>,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl ContextBuffer {
    pub fn new(now: Arc<dyn Fn() -> i64 + Send + Sync>) -> Self {
        Self { sessions: HashMap::new(), now }
    }

    fn get(&mut self, session_id: &str) -> &mut SessionContext {
        let now = (self.now)();
        if !self.sessions.contains_key(session_id) {
            self.sessions.insert(session_id.to_owned(), SessionContext { done: Vec::new(), open: None, touched: now });
            if self.sessions.len() > MAX_SESSIONS {
                self.forget_idle(true);
            }
        }
        let s = self.sessions.entry(session_id.to_owned()).or_insert_with(|| SessionContext { done: Vec::new(), open: None, touched: now });
        s.touched = now;
        s
    }

    pub fn user_message(&mut self, session_id: &str, text: &str, machine_sent: bool) {
        let words = person_text(text);
        let s = self.get(session_id);
        let open = s.open.get_or_insert_with(|| OpenTurn { machine_sent, ..OpenTurn::default() });
        // A message typed into a running turn joins it; the newest sender decides whose turn it is.
        if !words.is_empty() {
            open.user.push(capped(words));
            while open.user.len() > 1 && open.user.iter().map(|u| js_len(u)).sum::<usize>() > MAX_SIDE_CHARS {
                open.user.remove(0);
            }
        }
        open.machine_sent = machine_sent;
    }

    /// One event the chat sent its browsers. Only top-level text and tool names are looked at.
    pub fn stream_event(&mut self, session_id: &str, event: &Value) {
        match event["type"].as_str() {
            Some("text") => {
                // JavaScript's truthiness: an empty or missing parent is the top level.
                let top_level = event.get("parentToolUseId").is_none_or(|p| p.is_null() || p.as_bool() == Some(false) || p.as_str() == Some("") || p.as_f64() == Some(0.0));
                let Some(content) = event["content"].as_str().filter(|_| top_level) else { return };
                let s = self.get(session_id);
                let open = s.open.get_or_insert_with(OpenTurn::default);
                let joined = std::mem::take(&mut open.assistant) + content;
                open.assistant = capped(joined);
            }
            Some("tool_use") if event["tool"].as_str().is_some_and(vault_tool_name) => {
                let s = self.get(session_id);
                s.open.get_or_insert_with(OpenTurn::default).used_vault = true;
            }
            _ => {}
        }
    }

    /// The turn ended: its exchange joins the history, which is handed back with how it was sent.
    pub fn close_turn(&mut self, session_id: &str) -> ClosedTurn {
        let s = self.get(session_id);
        let open = s.open.take();
        // A turn that read the vault is never kept as context: its answer may repeat a value in a form the scrubber does
        // not recognise, and later turns would otherwise send it to the model.
        if let Some(o) = open.as_ref().filter(|o| !o.used_vault && (!o.user.is_empty() || !crate::basic::appearance::js_trim(&o.assistant).is_empty())) {
            s.done.push(Exchange { user: o.user.join("\n\n"), assistant: crate::basic::appearance::js_trim(&o.assistant).to_owned() });
            if s.done.len() > MAX_KEPT_EXCHANGES {
                let extra = s.done.len() - MAX_KEPT_EXCHANGES;
                s.done.drain(..extra);
            }
        }
        ClosedTurn {
            exchanges: s.done.clone(),
            machine_sent: open.as_ref().is_some_and(|o| o.machine_sent),
            used_vault: open.as_ref().is_some_and(|o| o.used_vault),
        }
    }

    pub fn rename(&mut self, old_id: &str, new_id: &str) {
        if let Some(s) = self.sessions.remove(old_id) {
            self.sessions.insert(new_id.to_owned(), s);
        }
    }

    /// Drops chats idle past the limit (and, when `force`, the oldest until under the cap).
    pub fn forget_idle(&mut self, force: bool) {
        let cutoff = (self.now)() - IDLE_FORGET_MS;
        self.sessions.retain(|_, s| s.touched >= cutoff);
        if !force || self.sessions.len() <= MAX_SESSIONS {
            return;
        }
        let mut oldest: Vec<(String, i64)> = self.sessions.iter().map(|(k, s)| (k.clone(), s.touched)).collect();
        oldest.sort_by_key(|(_, t)| *t);
        let extra = self.sessions.len() - MAX_SESSIONS;
        for (id, _) in oldest.into_iter().take(extra) {
            self.sessions.remove(&id);
        }
    }

    #[cfg(test)]
    pub fn size(&self) -> usize {
        self.sessions.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// From the rust-rewrite branch's `rules_tests.rs`: a reply quote around the person's words is not their words.
    #[test]
    fn the_person_text_drops_ppm_blocks_and_voice_markers() {
        assert_eq!(person_text("  fix it  "), "fix it");
        let reply = json!({"version":1,"sessionId":"s1","providerId":"claude","messageId":"m-1","role":"assistant","timestamp":"2026-12-08T11:55:00.000Z","quote":"q","truncated":false});
        let block = crate::assistant::provenance::encode_reply("này á", &crate::assistant::provenance::validate_reply(&reply).unwrap());
        assert_eq!(person_text(&block), "này á");
    }

    #[test]
    fn vault_tools_are_known_under_every_provider_s_name() {
        assert!(vault_tool_name("mcp__ppm-sessions__vault_read"));
        assert!(vault_tool_name("ppm_sessions:vault_list"));
        assert!(vault_tool_name("vault_propose"));
        assert!(!vault_tool_name("mcp__ppm-sessions__send_to_session"));
        assert!(!vault_tool_name("Read"));
    }

    #[test]
    fn only_the_person_s_words_and_the_top_level_answer_are_kept() {
        let mut b = ContextBuffer::new(Arc::new(|| 0));
        b.user_message("s", "fix it", false);
        b.stream_event("s", &json!({"type": "tool_result", "output": "SECRET TOOL OUTPUT"}));
        b.stream_event("s", &json!({"type": "text", "content": "subagent says", "parentToolUseId": "a1"}));
        b.stream_event("s", &json!({"type": "text", "content": "Done."}));
        let closed = b.close_turn("s");
        assert_eq!(closed.exchanges, vec![Exchange { user: "fix it".into(), assistant: "Done.".into() }]);
        assert!(!closed.machine_sent && !closed.used_vault);
    }

    #[test]
    fn at_most_six_exchanges_and_idle_chats_are_forgotten() {
        let clock = Arc::new(std::sync::atomic::AtomicI64::new(0));
        let c = clock.clone();
        let mut b = ContextBuffer::new(Arc::new(move || c.load(std::sync::atomic::Ordering::Relaxed)));
        for i in 0..8 {
            b.user_message("s", &format!("ask {i}"), false);
            b.stream_event("s", &json!({"type": "text", "content": format!("answer {i}")}));
            b.close_turn("s");
        }
        let closed = b.close_turn("s");
        assert_eq!(closed.exchanges.len(), MAX_KEPT_EXCHANGES);
        assert_eq!(closed.exchanges[0].user, "ask 2");
        clock.store(IDLE_FORGET_MS + 1, std::sync::atomic::Ordering::Relaxed);
        b.forget_idle(false);
        assert_eq!(b.size(), 0);
    }
}
