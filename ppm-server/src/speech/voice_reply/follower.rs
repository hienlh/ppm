//! Auto-listen (TS `voice-reply-follower.ts`): after a turn the user opened with a voice message (or any message they
//! sent, with "always"), the answer is read aloud on this host by itself and announced (`voice-reply:ready`), so PPM can
//! play it and the Telegram bridge can send it as a voice note. Without Auto-listen nothing is read; the user presses
//! Listen on an answer instead.
//!
//! Follows the chat lifecycle the way voice self-learning does ([`crate::speech::voice_chat_learning`]), so it works
//! with no browser open and for Telegram too:
//! - only a message that opens a turn in an idle chat: one arriving while a turn runs joins it or waits, and that
//!   answer is not its own;
//! - only the user's own words: origin `ws` or `telegram`, no `trace_origin` (a script posting through the socket), no
//!   forwarded card reply, another chat's message or a schedule's run. So a manager's card is never read aloud, nor a
//!   turn a watch or a schedule opened;
//! - only a turn that ended `done`: a stopped or failed answer says nothing.
//!
//! The answer's top-level text is collected as it streams (thinking and subagent text skipped). Whether Auto-listen is
//! on, and for which messages, is asked when the turn ends rather than when it starts (TS asks at both): the settings
//! row is read off the lifecycle loop, and a switch turned off mid-turn still stops the reading.
use super::events;
use super::speak::{self, Job, Seams};
use crate::assistant::telegram::ports::{self, Lifecycle, Outcome};
use crate::Server;
use std::collections::HashMap;

/// Text of one answer kept for its text key; past this the answer is not keyed by text (rare).
const MAX_KEYED_UNITS: usize = 400_000;
/// A follow nobody ended (the message was refused, the turn never closed) is dropped after this.
const FOLLOW_TTL_MS: i64 = 30 * 60 * 1000;
/// A message that never got a turn going stops counting as a running turn after this, so the next message opens one.
const UNSTARTED_TTL_MS: i64 = 2 * 60 * 1000;

#[derive(Clone, Copy, Debug)]
struct Running {
    at: i64,
    /// The provider has said something top-level: the turn is really under way.
    streamed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Followed {
    pub session_id: String,
    pub project_name: String,
    pub source: &'static str,
    /// The recording's stored path when a voice message opened the turn.
    pub voice_path: Option<String>,
    pub text: String,
    /// `text`'s length in UTF-16 units, as TS counts it.
    units: usize,
    pub started_at: i64,
}

/// A finished turn whose answer may be read aloud.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Ended {
    pub followed: Followed,
    pub answer: String,
}

#[derive(Default)]
pub(crate) struct Tracker {
    followed: HashMap<String, Followed>,
    running: HashMap<String, Running>,
}

impl Tracker {
    fn is_running(&mut self, session_id: &str, now_ms: i64) -> bool {
        let Some(r) = self.running.get(session_id) else { return false };
        if now_ms - r.at < if r.streamed { FOLLOW_TTL_MS } else { UNSTARTED_TTL_MS } {
            return true;
        }
        self.running.remove(session_id);
        false
    }

    /// The lifecycle missed events: what is followed may be wrong, so nothing is.
    pub(crate) fn on_lagged(&mut self) {
        self.followed.clear();
        self.running.clear();
    }

    pub(crate) fn on_lifecycle(&mut self, ev: &Lifecycle, now_ms: i64) -> Option<Ended> {
        match ev {
            Lifecycle::UserMessage { session_id, project_name, text, origin, trace_origin, .. } => {
                if self.is_running(session_id, now_ms) {
                    // A message pushed into the running turn: the chat shows it as a new row and the answer after it as
                    // that row's answer, so only the text from here on is the answer it shows.
                    if let Some(f) = self.followed.get_mut(session_id) {
                        f.text.clear();
                        f.units = 0;
                    }
                    return None;
                }
                self.running.insert(session_id.clone(), Running { at: now_ms, streamed: false });
                self.followed.remove(session_id);
                let source = match origin.as_str() {
                    "ws" => "ws",
                    "telegram" => "telegram",
                    _ => return None,
                };
                if trace_origin.is_some() {
                    return None;
                }
                let (content, senders) = crate::chat::rollout::decode_message_blocks(text);
                // Someone else's words, a card's forwarded reply or a schedule's prompt: not the user talking.
                if senders.any() {
                    return None;
                }
                let voice_path = crate::speech::voice_hints::own_voice_part(&content).map(|p| p.path);
                self.followed.retain(|_, f| now_ms - f.started_at <= FOLLOW_TTL_MS);
                self.followed.insert(
                    session_id.clone(),
                    Followed { session_id: session_id.clone(), project_name: project_name.clone(), source, voice_path, text: String::new(), units: 0, started_at: now_ms },
                );
                None
            }
            Lifecycle::Stream { session_id, event } => {
                let subagent = event.get("parentToolUseId").is_some_and(|v| !v.is_null() && v.as_str() != Some(""));
                let kind = event["type"].as_str().unwrap_or("");
                if !subagent && matches!(kind, "text" | "thinking" | "tool_use") {
                    self.running.entry(session_id.clone()).and_modify(|r| r.streamed = true).or_insert(Running { at: now_ms, streamed: true });
                }
                let f = self.followed.get_mut(session_id)?;
                if subagent || kind != "text" {
                    return None;
                }
                let piece = event["content"].as_str()?;
                // Kept whole (to a generous bound) for the text key, which the chat works out from the whole answer;
                // only what goes to speech is cut.
                if f.units < MAX_KEYED_UNITS {
                    f.text.push_str(piece);
                    f.units += piece.encode_utf16().count();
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
                if *outcome != Outcome::Done || cancelled_by.is_some() || now_ms - f.started_at > FOLLOW_TTL_MS {
                    return None;
                }
                let streamed = crate::basic::appearance::js_trim(&f.text);
                let answer = (if streamed.is_empty() { final_text.as_deref().map(crate::basic::appearance::js_trim).unwrap_or("") } else { streamed }).to_owned();
                (!answer.is_empty()).then_some(Ended { followed: f, answer })
            }
            _ => None,
        }
    }
}

/// Reads one finished answer aloud, when Auto-listen still says so. `turn_id` and `anchor` were taken as the turn ended.
async fn speak_ended(s: Server, ended: Ended, turn_id: Option<String>, anchor: Option<String>) {
    let f = &ended.followed;
    let settings = match crate::api::db(s.clone(), |db| Ok(crate::speech::tts::settings::read(db))).await {
        Ok(v) => v,
        Err(_) => return,
    };
    if settings["enabled"] != true || (f.voice_path.is_none() && settings["when"] != "always") {
        return;
    }
    // With the browser voice (the default) the tab that sent the message reads the answer itself; only a Telegram
    // voice note needs a file made here.
    if f.source != "telegram" && !crate::speech::tts::settings::host_reads_every_reply(&settings) {
        return;
    }
    let home = s.home.clone();
    if !tokio::task::spawn_blocking(move || crate::speech::tts::install::installed(&home)).await.unwrap_or(false) {
        if f.source == "telegram" {
            let lang = if super::spoken::looks_vietnamese(&ended.answer) { "vi" } else { "en" };
            events::emit_no_voice(events::NoVoice { session_id: f.session_id.clone(), lang, unreadable: None });
        }
        return;
    }
    let keys = events::keys_of(&ended.answer, f.voice_path.as_deref(), turn_id.as_deref());
    // Listen was pressed on this answer already: it has its reply, and someone has heard it.
    if speak::existing(&s, &f.session_id, &keys).await.is_some() {
        return;
    }
    let job = Job { session_id: f.session_id.clone(), answer: ended.answer.clone(), keys, source: f.source, anchor, requested: false };
    // One stream per answer (Listen pressed meanwhile follows this one).
    let (stream, _) = speak::start(&s, job, Seams::default());
    stream.wait().await;
}

pub fn start(server: Server) {
    let Some(p) = ports::get() else { return };
    let mut rx = p.lifecycle.subscribe();
    tokio::spawn(async move {
        let mut tracker = Tracker::default();
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    if let Lifecycle::Migrated { old_session_id, new_session_id } = &ev {
                        super::lang_memo::rename(old_session_id, new_session_id);
                    }
                    let now_ms = jiff::Timestamp::now().as_millisecond();
                    let Some(ended) = tracker.on_lifecycle(&ev, now_ms) else { continue };
                    // Which Telegram answer this is, taken now rather than once the audio exists, when the user's next
                    // message may already have an answer of its own.
                    let anchor = crate::assistant::telegram::own_answers::anchor_answer_turn(&ended.followed.session_id, ended.followed.started_at);
                    let s = server.clone();
                    tokio::spawn(async move {
                        let f = &ended.followed;
                        let turn_id = crate::tab_tools::session_history::newest_turn_id(&s, &f.project_name, &f.session_id).await;
                        speak_ended(s, ended, turn_id, anchor).await;
                    });
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => tracker.on_lagged(),
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn user(sid: &str, text: &str, origin: &str) -> Lifecycle {
        Lifecycle::UserMessage { session_id: sid.into(), project_name: "app".into(), text: text.into(), origin: origin.into(), trace_origin: None, image_count: 0 }
    }
    fn text(sid: &str, piece: &str) -> Lifecycle {
        Lifecycle::Stream { session_id: sid.into(), event: json!({"type": "text", "content": piece}) }
    }
    fn ended(sid: &str, outcome: Outcome) -> Lifecycle {
        Lifecycle::TurnEnded { session_id: sid.into(), outcome, final_text: Some("final".into()), error: None, cancelled_by: None, turn_still_running: false, origin: None, stop: None }
    }

    #[test]
    fn the_answer_to_the_users_own_message_is_followed_to_the_end() {
        let mut t = Tracker::default();
        assert_eq!(t.on_lifecycle(&user("s", "hello", "telegram"), 1), None);
        t.on_lifecycle(&text("s", "Dạ, "), 2);
        t.on_lifecycle(&Lifecycle::Stream { session_id: "s".into(), event: json!({"type": "text", "content": "sub", "parentToolUseId": "t1"}) }, 3);
        t.on_lifecycle(&Lifecycle::Stream { session_id: "s".into(), event: json!({"type": "thinking", "content": "hmm"}) }, 3);
        t.on_lifecycle(&text("s", "em xong rồi. "), 4);
        let got = t.on_lifecycle(&ended("s", Outcome::Done), 5).expect("followed");
        assert_eq!(got.answer, "Dạ, em xong rồi.");
        assert_eq!((got.followed.source, got.followed.voice_path.as_deref(), got.followed.started_at), ("telegram", None, 1));
        assert_eq!(t.on_lifecycle(&ended("s", Outcome::Done), 6), None, "followed once");
    }

    #[test]
    fn nothing_is_followed_for_others_words_a_script_or_a_turn_that_did_not_finish() {
        let mut t = Tracker::default();
        for (sid, ev) in [
            ("a", user("a", "x", "schedule")),
            ("b", Lifecycle::UserMessage { session_id: "b".into(), project_name: "app".into(), text: "x".into(), origin: "ws".into(), trace_origin: Some("script".into()), image_count: 0 }),
            ("c", user("c", "hi\n\n<ppm-from-session-v1>\n{}\n</ppm-from-session-v1>", "ws")),
            ("d", user("d", "<ppm-schedule-run-v1>\n{}\n</ppm-schedule-run-v1>\n\nrun", "ws")),
        ] {
            t.on_lifecycle(&ev, 1);
            t.on_lifecycle(&text(sid, "answer"), 2);
            assert_eq!(t.on_lifecycle(&ended(sid, Outcome::Done), 3), None, "{sid}");
        }
        t.on_lifecycle(&user("e", "x", "ws"), 1);
        t.on_lifecycle(&text("e", "answer"), 2);
        assert_eq!(t.on_lifecycle(&ended("e", Outcome::Stopped), 3), None);
        t.on_lifecycle(&user("f", "x", "ws"), 1);
        let cancelled = Lifecycle::TurnEnded { session_id: "f".into(), outcome: Outcome::Done, final_text: None, error: None, cancelled_by: Some("user".into()), turn_still_running: false, origin: None, stop: None };
        assert_eq!(t.on_lifecycle(&cancelled, 3), None);
    }

    #[test]
    fn a_message_pushed_into_a_running_turn_restarts_the_answer_and_a_migrated_chat_is_still_followed() {
        let mut t = Tracker::default();
        t.on_lifecycle(&user("s", "first", "ws"), 1);
        t.on_lifecycle(&text("s", "old part"), 2);
        t.on_lifecycle(&user("s", "second", "ws"), 3);
        t.on_lifecycle(&text("s", "new part"), 4);
        t.on_lifecycle(&Lifecycle::Migrated { old_session_id: "s".into(), new_session_id: "s2".into() }, 5);
        let got = t.on_lifecycle(&ended("s2", Outcome::Done), 6).expect("followed");
        assert_eq!((got.answer.as_str(), got.followed.session_id.as_str()), ("new part", "s2"));
        // No streamed text: the turn's final text is the answer.
        t.on_lifecycle(&user("q", "x", "ws"), 10);
        assert_eq!(t.on_lifecycle(&ended("q", Outcome::Done), 11).map(|e| e.answer), Some("final".into()));
    }

    #[test]
    fn a_message_that_never_started_a_turn_stops_blocking_the_next_after_two_minutes() {
        let mut t = Tracker::default();
        t.on_lifecycle(&user("s", "refused", "ws"), 0);
        t.on_lifecycle(&user("s", "again", "ws"), UNSTARTED_TTL_MS + 1);
        t.on_lifecycle(&text("s", "answer"), UNSTARTED_TTL_MS + 2);
        assert!(t.on_lifecycle(&ended("s", Outcome::Done), UNSTARTED_TTL_MS + 3).is_some());
    }
}
