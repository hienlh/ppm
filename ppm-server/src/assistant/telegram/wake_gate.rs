//! Holds back the Telegram mirror of a turn PPM started on its own until it is clear the Assistant
//! has something to say (`assistant-telegram-wake-gate.ts`, pin `b22b8718`).
//!
//! A wake turn whose whole answer is `[no reply]` (the cards were already in front of the user)
//! never reaches the phone: not the news line, not its tool calls, not the text. Anything else is
//! released as it would have been, in order, the moment the text stops looking like the start of
//! `[no reply]`.
use super::ports::Outcome as TurnOutcome;
use std::collections::HashMap;

pub const NO_REPLY_TEXT: &str = "[no reply]";
pub const WATCH_NEWS_LINE: &str = "🔔 PPM: news about a watched chat";
pub const MANAGER_NEWS_LINE: &str = "🔔 PPM: news from manager chats";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    pub text: String,
    pub tools: Vec<String>,
    /// The line that announces the turn on Telegram once it is released.
    pub line: Option<String>,
}

#[derive(Default)]
pub struct WakeTurnGate {
    held: HashMap<String, Held>,
}

impl WakeTurnGate {
    /// A wake turn began in this session: hold it, and the line that will announce it.
    pub fn hold(&mut self, session_id: &str, line: Option<String>) {
        self.held.insert(
            session_id.to_owned(),
            Held { text: String::new(), tools: Vec::new(), line },
        );
    }

    pub fn is_held(&self, session_id: &str) -> bool {
        self.held.contains_key(session_id)
    }

    /// A tool call of a held turn, kept for the release.
    pub fn tool(&mut self, session_id: &str, name: &str) {
        if let Some(h) = self.held.get_mut(session_id) {
            h.tools.push(name.to_owned());
        }
    }

    /// Text of a held turn. Returns what to release (the held tools and all the text so far) once
    /// the text can no longer be `[no reply]`; `None` while it still could be.
    pub fn text(&mut self, session_id: &str, chunk: &str) -> Option<Held> {
        {
            let h = self.held.get_mut(session_id)?;
            h.text.push_str(chunk);
            let sofar = h.text.trim_start().to_lowercase();
            if sofar.encode_utf16().count() <= NO_REPLY_TEXT.len() + 2
                && NO_REPLY_TEXT.starts_with(sofar.trim_end())
            {
                return None;
            }
        }
        self.held.remove(session_id)
    }

    /// The held turn ended: what to release, or `None` when it said nothing worth sending.
    #[cfg(test)]
    pub fn end(&mut self, session_id: &str, outcome: TurnOutcome) -> Option<Held> {
        self.end_with_final(session_id, outcome, None)
    }

    /// Same as [`Self::end`], using `final_text` only when nothing was streamed during the turn.
    pub fn end_with_final(
        &mut self,
        session_id: &str,
        outcome: TurnOutcome,
        final_text: Option<&str>,
    ) -> Option<Held> {
        let mut h = self.held.remove(session_id)?;
        if h.text.is_empty() {
            if let Some(ft) = final_text.filter(|t| !t.is_empty()) {
                h.text.push_str(ft);
            }
        }
        let said = h.text.trim().to_lowercase();
        if outcome == TurnOutcome::Done
            && (said == NO_REPLY_TEXT || (said.is_empty() && h.tools.is_empty()))
        {
            return None;
        }
        Some(h)
    }

    pub fn rename(&mut self, old_id: &str, new_id: &str) {
        if let Some(h) = self.held.remove(old_id) {
            self.held.insert(new_id.to_owned(), h);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_reply_and_silent_empty_turns_stay_held_and_drop_on_done() {
        let mut gate = WakeTurnGate::default();
        gate.hold("s1", Some(MANAGER_NEWS_LINE.into()));
        assert!(gate.is_held("s1"));
        gate.tool("s1", "projects_list");
        assert!(gate.text("s1", "  [NO ").is_none());
        assert!(gate.text("s1", "Reply]\n").is_none());
        assert!(gate.is_held("s1"));
        assert_eq!(gate.end("s1", TurnOutcome::Done), None);
        assert!(!gate.is_held("s1"));

        // Empty turn with no tools also drops silently on Done.
        gate.hold("s2", Some(WATCH_NEWS_LINE.into()));
        assert_eq!(gate.end("s2", TurnOutcome::Done), None);

        // Empty turn WITH tools releases so the user sees what ran.
        gate.hold("s3", Some(WATCH_NEWS_LINE.into()));
        gate.tool("s3", "ppm_status");
        let released = gate.end("s3", TurnOutcome::Done).expect("tools release on done");
        assert_eq!(released.tools, vec!["ppm_status"]);
        assert_eq!(released.line.as_deref(), Some(WATCH_NEWS_LINE));

        // Stopped/failed turn releases even if text matched `[no reply]`.
        gate.hold("s4", None);
        assert!(gate.text("s4", "[no reply]").is_none());
        assert!(gate.end("s4", TurnOutcome::Failed).is_some());
    }

    #[test]
    fn diverging_text_releases_immediately_and_rename_moves_held_state() {
        let mut gate = WakeTurnGate::default();
        gate.hold("old", Some(MANAGER_NEWS_LINE.into()));
        gate.tool("old", "chat_status");
        assert!(gate.text("old", "[no ").is_none());
        gate.rename("old", "new");
        assert!(!gate.is_held("old"));
        assert!(gate.is_held("new"));
        let released = gate.text("new", "problem, deploy is ready").expect("diverged text releases");
        assert!(!gate.is_held("new"));
        assert_eq!(released.line.as_deref(), Some(MANAGER_NEWS_LINE));
        assert_eq!(released.tools, vec!["chat_status"]);
        assert_eq!(released.text, "[no problem, deploy is ready");
    }
}
