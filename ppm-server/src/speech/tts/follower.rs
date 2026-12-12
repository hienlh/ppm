//! Auto-listen (TS `voice-reply/voice-reply-follower.ts`): after a turn the user opened with a voice message (or any
//! message they sent, with "always"), the answer is read aloud on this host and announced (`voice-reply:ready`), so PPM
//! can play it and the Telegram bridge can send it as a voice note. Follows the chat lifecycle, so it works with no
//! browser open and for Telegram too:
//! - only a message that opens a turn in an idle chat: one arriving while a turn runs joins it, and that answer is not
//!   its own;
//! - only the user's own words: origin `ws` or `telegram`, no `trace_origin`, no forwarded card reply, another chat's
//!   message or a schedule's run;
//! - only a turn that ended `done`.
use crate::assistant::telegram::ports::{Lifecycle, Outcome};
use std::collections::HashMap;

/// Text of one answer kept for its text key.
const MAX_KEYED_CHARS: usize = 400_000;
const FOLLOW_TTL_MS: i64 = 30 * 60 * 1000;
/// A message that never got a turn going stops counting as a running turn after this.
const UNSTARTED_TTL_MS: i64 = 2 * 60 * 1000;

#[derive(Clone, Debug, PartialEq)]
pub struct Followed {
    pub session_id: String,
    pub source: String,
    pub voice_path: Option<String>,
    pub text: String,
    pub started_at: i64,
}

/// A finished turn whose answer is to be read aloud.
#[derive(Debug, PartialEq)]
pub struct ToSpeak {
    pub followed: Followed,
    pub answer: String,
}

struct Running {
    at: i64,
    streamed: bool,
}

/// What decides whether a user message is followed: the reply settings, and whether the engine is on disk.
pub struct Gate {
    pub enabled: bool,
    pub installed: bool,
    pub always: bool,
}

/// Blocks only PPM writes: a message carrying one is not the user talking.
fn someone_elses_words(text: &str) -> bool {
    ["<ppm-from-session-v1>", "<ppm-user-words-v1>", "<ppm-card-context-v1>", "<ppm-schedule-run-v1>"].iter().any(|b| text.contains(b))
}

#[derive(Default)]
pub struct Tracker {
    followed: HashMap<String, Followed>,
    running: HashMap<String, Running>,
}

impl Tracker {
    fn is_running(&mut self, session: &str, now: i64) -> bool {
        let Some(r) = self.running.get(session) else { return false };
        if now - r.at < if r.streamed { FOLLOW_TTL_MS } else { UNSTARTED_TTL_MS } {
            return true;
        }
        self.running.remove(session);
        false
    }

    pub fn on_lagged(&mut self) {
        self.followed.clear();
        self.running.clear();
    }

    /// One lifecycle event; `gate` is asked only for a message that would be followed.
    pub fn on_event(&mut self, event: &Lifecycle, now: i64, gate: impl FnOnce() -> Gate) -> Option<ToSpeak> {
        match event {
            Lifecycle::UserMessage { session_id, text, origin, trace_origin, .. } => {
                if self.is_running(session_id, now) {
                    // Pushed into the running turn: the chat shows the answer after it as that row's answer.
                    if let Some(f) = self.followed.get_mut(session_id) {
                        f.text.clear();
                    }
                    return None;
                }
                self.running.insert(session_id.clone(), Running { at: now, streamed: false });
                self.followed.remove(session_id);
                if (origin != "ws" && origin != "telegram") || trace_origin.is_some() || someone_elses_words(text) {
                    return None;
                }
                let g = gate();
                if !g.enabled || !g.installed {
                    return None;
                }
                let voice = crate::speech::voice_hints::own_voice_part(text);
                if voice.is_none() && !g.always {
                    return None;
                }
                self.followed.insert(
                    session_id.clone(),
                    Followed { session_id: session_id.clone(), source: origin.clone(), voice_path: voice.map(|v| v.path), text: String::new(), started_at: now },
                );
                None
            }
            Lifecycle::Stream { session_id, event } => {
                let sub = event.get("parentToolUseId").is_some_and(|v| !v.is_null() && v.as_str() != Some(""));
                let kind = event["type"].as_str().unwrap_or("");
                if !sub && matches!(kind, "text" | "thinking" | "tool_use") {
                    self.running.entry(session_id.clone()).or_insert(Running { at: now, streamed: true }).streamed = true;
                }
                if let (Some(f), false, "text", Some(chunk)) = (self.followed.get_mut(session_id), sub, kind, event["content"].as_str()) {
                    if f.text.len() < MAX_KEYED_CHARS {
                        f.text.push_str(chunk);
                    }
                }
                None
            }
            Lifecycle::Migrated { old_session_id, new_session_id } => {
                if let Some(r) = self.running.remove(old_session_id) {
                    self.running.insert(new_session_id.clone(), r);
                }
                if let Some(mut f) = self.followed.remove(old_session_id) {
                    f.session_id = new_session_id.clone();
                    self.followed.insert(new_session_id.clone(), f);
                }
                None
            }
            Lifecycle::TurnEnded { session_id, outcome, final_text, cancelled_by, turn_still_running, .. } => {
                if *turn_still_running {
                    return None;
                }
                self.running.remove(session_id);
                let f = self.followed.remove(session_id)?;
                if !matches!(outcome, Outcome::Done) || cancelled_by.is_some() || now - f.started_at > FOLLOW_TTL_MS {
                    return None;
                }
                let answer = match f.text.trim() {
                    "" => final_text.as_deref().unwrap_or("").trim().to_owned(),
                    t => t.to_owned(),
                };
                (!answer.is_empty()).then(|| ToSpeak { followed: f, answer })
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn msg(text: &str, origin: &str) -> Lifecycle {
        Lifecycle::UserMessage { session_id: "s".into(), project_name: "p".into(), text: text.into(), origin: origin.into(), trace_origin: None, image_count: 0 }
    }
    fn text(c: &str, sub: bool) -> Lifecycle {
        let mut e = json!({"type": "text", "content": c});
        if sub {
            e["parentToolUseId"] = json!("t1");
        }
        Lifecycle::Stream { session_id: "s".into(), event: e }
    }
    fn ended(outcome: Outcome) -> Lifecycle {
        Lifecycle::TurnEnded { session_id: "s".into(), outcome, final_text: None, error: None, cancelled_by: None, turn_still_running: false, origin: None, stop: None }
    }
    fn on() -> Gate {
        Gate { enabled: true, installed: true, always: true }
    }

    #[test]
    fn an_always_turn_is_read_with_its_top_level_text_only() {
        let mut t = Tracker::default();
        t.on_event(&msg("hello", "ws"), 0, on);
        t.on_event(&text("Answer ", false), 1, on);
        t.on_event(&text("hidden", true), 2, on);
        t.on_event(&text("here.", false), 3, on);
        let got = t.on_event(&ended(Outcome::Done), 4, on).unwrap();
        assert_eq!((got.answer.as_str(), got.followed.source.as_str()), ("Answer here.", "ws"));
    }

    #[test]
    fn nothing_is_read_for_a_stopped_turn_a_script_a_forward_or_a_plain_message_without_always() {
        let mut t = Tracker::default();
        t.on_event(&msg("hello", "ws"), 0, on);
        t.on_event(&text("x", false), 1, on);
        assert!(t.on_event(&ended(Outcome::Stopped), 2, on).is_none());
        t.on_event(&msg("hello", "schedule"), 10, on);
        assert!(t.on_event(&ended(Outcome::Done), 11, on).is_none());
        t.on_event(&msg("x\n\n<ppm-user-words-v1>\n{}\n</ppm-user-words-v1>", "ws"), 20, on);
        assert!(t.on_event(&ended(Outcome::Done), 21, on).is_none());
        t.on_event(&msg("hello", "telegram"), 30, || Gate { enabled: true, installed: true, always: false });
        t.on_event(&text("a", false), 31, on);
        assert!(t.on_event(&ended(Outcome::Done), 32, on).is_none());
        t.on_event(&msg("hello", "ws"), 40, || Gate { enabled: false, installed: true, always: true });
        assert!(t.on_event(&ended(Outcome::Done), 41, on).is_none());
    }

    #[test]
    fn a_message_pushed_into_a_running_turn_restarts_the_answer_and_a_migrated_session_keeps_its_follow() {
        let mut t = Tracker::default();
        t.on_event(&msg("first", "ws"), 0, on);
        t.on_event(&text("old part", false), 1, on);
        t.on_event(&msg("second", "ws"), 2, on);
        t.on_event(&text("new part", false), 3, on);
        t.on_event(&Lifecycle::Migrated { old_session_id: "s".into(), new_session_id: "s2".into() }, 4, on);
        let end = Lifecycle::TurnEnded { session_id: "s2".into(), outcome: Outcome::Done, final_text: None, error: None, cancelled_by: None, turn_still_running: false, origin: None, stop: None };
        let got = t.on_event(&end, 5, on).unwrap();
        assert_eq!((got.answer.as_str(), got.followed.session_id.as_str()), ("new part", "s2"));
    }
}
