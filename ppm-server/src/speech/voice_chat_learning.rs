//! Self-learning from the chat's own `"Hiểu là: heard → meant"` opening line
//! (`src/services/voice-message/voice-chat-learning.ts`):
//! subscribes to the chat lifecycle bus, follows idle voice turns that carried a server-written
//! `<ppm-voice-hints-v1>` block, captures the answer's first top-level text line, and counts
//! valid `heard → meant` pairs atomically toward learned words (requiring 3 distinct chat/day readings).
use super::{
    voice::{
        record_cleanup_replacements_in_tx, replacement_kind, word_used_in, LearnReading, Replacement,
    },
    voice_hints::{decode_user_voice_hints, own_voice_part},
    voice_understood::{split_understood_line, UnderstoodPair},
};
use crate::{
    api,
    assistant::telegram::ports::{self, Lifecycle, Outcome},
    basic::appearance::js_trim,
    logs::redact::redact_secrets_only,
    voice_settings, Server,
};
use icu_normalizer::ComposingNormalizer;
use regex::Regex;
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

const MAX_CAPTURE_UNITS: usize = 600;
const FOLLOW_TTL_MS: i64 = 30 * 60 * 1000;
const CLEANUP_MAX_WORDS: usize = 4;
const CLEANUP_MAX_TO_CHARS: usize = 40;
const CLEANUP_MAX_FROM_CHARS: usize = 60;

static HAS_LETTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{L}").unwrap());

fn nfc_lower(s: &str) -> String {
    ComposingNormalizer::new_nfc().normalize(s).to_lowercase()
}

fn is_js_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

/// Whether `text` holds a secret PPM never stores as a learned word (`holdsSecret`).
pub(crate) fn holds_secret(text: &str) -> bool {
    redact_secrets_only(text) != text
}

/// `"Voices"` and `"Voice"`, `"routes"` and `"route"`: same word, not a misheard one (`pluralOnly`).
pub(crate) fn plural_only(a: &str, b: &str) -> bool {
    let x = nfc_lower(a);
    let y = nfc_lower(b);
    let plural = |one: &str, many: &str| many == format!("{one}s") || many == format!("{one}es");
    x != y && (plural(&x, &y) || plural(&y, &x))
}

/// Filters understood pairs into replacements worth counting and skipped items with reasons (`chatReadings`).
pub(crate) fn chat_readings(
    transcript: &str,
    pairs: &[UnderstoodPair],
    known: &HashSet<String>,
) -> (Vec<Replacement>, Vec<LearnReading>) {
    let mut found = Vec::new();
    let mut skipped = Vec::new();
    let mut skip = |from: &str, to: &str, reason: &'static str| {
        skipped.push(LearnReading {
            from: from.to_owned(),
            to: to.to_owned(),
            status: "skipped",
            hits: None,
            reason: Some(reason),
        });
    };
    for pair in pairs {
        if holds_secret(&pair.heard) || holds_secret(&pair.meant) {
            skip("…", "…", "secret");
            continue;
        }
        if !word_used_in(transcript, &pair.heard) {
            skip(&pair.heard, &pair.meant, "not-in-transcript");
            continue;
        }
        if nfc_lower(&pair.heard) == nfc_lower(&pair.meant) {
            skip(&pair.heard, &pair.meant, "case-only");
            continue;
        }
        if word_used_in(transcript, &pair.meant) {
            skip(&pair.heard, &pair.meant, "already-spelled");
            continue;
        }
        if plural_only(&pair.heard, &pair.meant) {
            skip(&pair.heard, &pair.meant, "plural-only");
            continue;
        }
        let heard_words = pair.heard.split(is_js_space).filter(|w| !w.is_empty()).count();
        let meant_words = pair.meant.split(is_js_space).filter(|w| !w.is_empty()).count();
        if heard_words > CLEANUP_MAX_WORDS
            || meant_words > CLEANUP_MAX_WORDS
            || pair.meant.encode_utf16().count() > CLEANUP_MAX_TO_CHARS
            || pair.heard.encode_utf16().count() > CLEANUP_MAX_FROM_CHARS
            || !HAS_LETTER.is_match(&pair.meant)
        {
            skip(&pair.heard, &pair.meant, "too-long");
            continue;
        }
        found.push(Replacement {
            from: pair.heard.clone(),
            to: pair.meant.clone(),
            kind: replacement_kind(&pair.meant, known),
        });
    }
    (found, skipped)
}

/// Atomically reads `voice_message` settings, checks `selfLearningOn && learn_from_chat`,
/// filters pairs against `transcript` and project vocabulary, and records counted chat readings
/// inside a single `BEGIN IMMEDIATE` transaction (`learnFromUnderstood`).
pub(crate) fn learn_from_understood_in_db(
    db: &mut rusqlite::Connection,
    project: &str,
    transcript: &str,
    pairs: &[UnderstoodPair],
    now_ms: i64,
    chat_id: Option<&str>,
    tz_override: Option<&str>,
) -> Result<Option<Vec<LearnReading>>, String> {
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let mut cfg = voice_settings::read_config_strict(&tx)?;
    if !voice_settings::self_learning_on(&cfg) || cfg["learn_from_chat"] != true {
        return Ok(None);
    }
    let known: HashSet<String> = voice_settings::vocabulary_of(&cfg, project)
        .into_iter()
        .map(|w| w.to_lowercase())
        .collect();
    let (found, skipped) = chat_readings(transcript, pairs, &known);
    let mut items = skipped;
    if !found.is_empty() {
        let zone = tz_override
            .map(str::to_owned)
            .or_else(|| crate::assistant::telegram::tasks_deck::user_timezone(&tx));
        let (_learned, recorded) = record_cleanup_replacements_in_tx(
            &tx,
            &mut cfg,
            project,
            &found,
            &known,
            now_ms,
            "chat",
            chat_id,
            zone.as_deref(),
        )?;
        items.extend(recorded);
        tx.commit().map_err(|e| e.to_string())?;
    }
    Ok(Some(items))
}

#[derive(Clone, Debug)]
struct Followed {
    chat_id: String,
    project: String,
    transcript: String,
    text: String,
    open: bool,
    overflowed: bool,
    started_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingLearning {
    pub(crate) project: String,
    pub(crate) transcript: String,
    pub(crate) pairs: Vec<UnderstoodPair>,
    pub(crate) chat_id: String,
    pub(crate) at_ms: i64,
}

/// Pure state machine tracking followed voice turns across lifecycle events (`startVoiceChatLearning`).
#[derive(Default)]
pub(crate) struct ChatLearningTracker {
    followed: HashMap<String, Followed>,
    running: HashSet<String>,
}

impl ChatLearningTracker {
    pub(crate) fn on_lagged(&mut self) {
        self.followed.clear();
        self.running.clear();
    }

    pub(crate) fn on_lifecycle(&mut self, event: &Lifecycle, now_ms: i64) -> Option<PendingLearning> {
        match event {
            Lifecycle::UserMessage {
                session_id,
                project_name,
                text,
                origin,
                trace_origin,
                ..
            } => {
                if self.running.contains(session_id) {
                    return None;
                }
                self.running.insert(session_id.clone());
                self.followed.remove(session_id);
                if (origin != "ws" && origin != "telegram") || trace_origin.is_some() {
                    return None;
                }
                let (body, voice_hints) = decode_user_voice_hints(text);
                if voice_hints.is_none() {
                    return None;
                }
                let part = own_voice_part(&body)?;
                let transcript = js_trim(&part.transcript).to_owned();
                if transcript.is_empty() || project_name.is_empty() {
                    return None;
                }
                // Drop abandoned entries that never received TurnEnded.
                self.followed.retain(|_, f| now_ms - f.started_at <= FOLLOW_TTL_MS);
                self.followed.insert(
                    session_id.clone(),
                    Followed {
                        chat_id: session_id.clone(),
                        project: project_name.clone(),
                        transcript,
                        text: String::new(),
                        open: true,
                        overflowed: false,
                        started_at: now_ms,
                    },
                );
                None
            }
            Lifecycle::Stream { session_id, event } => {
                let subagent = event
                    .get("parentToolUseId")
                    .is_some_and(|v| !v.is_null() && v.as_str() != Some(""));
                let kind = event["type"].as_str().unwrap_or("");
                if !subagent && matches!(kind, "text" | "thinking" | "tool_use") {
                    self.running.insert(session_id.clone());
                }
                let Some(f) = self.followed.get_mut(session_id) else {
                    return None;
                };
                if !f.open || subagent || kind == "thinking" {
                    return None;
                }
                if kind != "text" {
                    if !js_trim(&f.text).is_empty() && matches!(kind, "tool_use" | "approval_request") {
                        f.open = false;
                    }
                    return None;
                }
                let Some(delta) = event["content"].as_str() else {
                    return None;
                };
                // Only the opening line (before the first `\n` after leading whitespace) is ever
                // consumed; never retain trailing body text from the chunk or an overflowed buffer.
                if let Some(start) = f.text.char_indices().find(|(_, c)| !is_js_space(*c)).map(|(i, _)| i) {
                    if let Some(nl) = delta.find('\n') {
                        if start > 0 {
                            f.text.drain(..start);
                        }
                        f.text.push_str(&delta[..nl]);
                        f.open = false;
                    } else if f.text.encode_utf16().count() + delta.encode_utf16().count() >= MAX_CAPTURE_UNITS {
                        f.open = false;
                        f.overflowed = true;
                        f.text.clear();
                    } else {
                        f.text.push_str(delta);
                    }
                } else if let Some(start) = delta.char_indices().find(|(_, c)| !is_js_space(*c)).map(|(i, _)| i) {
                    if let Some(rel_nl) = delta[start..].find('\n') {
                        f.text.clear();
                        f.text.push_str(&delta[start..start + rel_nl]);
                        f.open = false;
                    } else if f.text.encode_utf16().count() + delta.encode_utf16().count() >= MAX_CAPTURE_UNITS {
                        f.open = false;
                        f.overflowed = true;
                        f.text.clear();
                    } else {
                        f.text.push_str(delta);
                    }
                } else if f.text.encode_utf16().count() + delta.encode_utf16().count() >= MAX_CAPTURE_UNITS {
                    f.open = false;
                    f.overflowed = true;
                    f.text.clear();
                } else {
                    f.text.push_str(delta);
                }
                None
            }
            Lifecycle::ApprovalShown { session_id, .. } => {
                if let Some(f) = self.followed.get_mut(session_id) {
                    if f.open && !js_trim(&f.text).is_empty() {
                        f.open = false;
                    }
                }
                None
            }
            Lifecycle::Migrated {
                old_session_id,
                new_session_id,
            } => {
                if self.running.remove(old_session_id) {
                    self.running.insert(new_session_id.clone());
                }
                if let Some(f) = self.followed.remove(old_session_id) {
                    self.followed.insert(new_session_id.clone(), f);
                }
                None
            }
            Lifecycle::TurnEnded {
                session_id,
                outcome,
                turn_still_running,
                ..
            } => {
                if *turn_still_running {
                    return None;
                }
                self.running.remove(session_id);
                let f = self.followed.remove(session_id)?;
                if *outcome != Outcome::Done || f.overflowed {
                    return None;
                }
                if now_ms - f.started_at > FOLLOW_TTL_MS {
                    return None;
                }
                let (pairs, _) = split_understood_line(&f.text, true)?;
                Some(PendingLearning {
                    project: f.project,
                    transcript: f.transcript,
                    pairs,
                    chat_id: f.chat_id,
                    at_ms: now_ms,
                })
            }
            _ => None,
        }
    }
}

/// Spawns the server-wide lifecycle listener for chat self-learning (`startVoiceChatLearning`).
pub fn start(server: Server) {
    let Some(p) = ports::get() else {
        return;
    };
    let mut rx = p.lifecycle.subscribe();
    tokio::spawn(async move {
        let mut tracker = ChatLearningTracker::default();
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    let now_ms = jiff::Timestamp::now().as_millisecond();
                    if let Some(pending) = tracker.on_lifecycle(&ev, now_ms) {
                        let s = server.clone();
                        tokio::spawn(async move {
                            let _ = api::db(s, move |db| {
                                let _ = learn_from_understood_in_db(
                                    db,
                                    &pending.project,
                                    &pending.transcript,
                                    &pending.pairs,
                                    pending.at_ms,
                                    Some(&pending.chat_id),
                                    None,
                                );
                                Ok(())
                            })
                            .await;
                        });
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    tracker.on_lagged();
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        assistant::telegram::voice_card::{encode_voice_part, VoicePart},
        notifications,
        speech::voice_hints::{encode_voice_hints, VoiceHints},
    };
    use serde_json::json;

    fn sample_voice_msg(transcript: &str, with_hints: bool) -> String {
        let base = encode_voice_part(&VoicePart {
            path: "/scratch/uploads/abcd1234-voice-1.webm".into(),
            duration_sec: 4.0,
            transcript: transcript.into(),
        });
        if with_hints {
            encode_voice_hints(
                &base,
                Some(&VoiceHints {
                    version: 1,
                    misheard: vec![],
                    close: vec![],
                }),
            )
            .unwrap()
        } else {
            base
        }
    }

    #[test]
    fn plural_only_and_chat_readings_filter_every_guard() {
        assert!(plural_only("routes", "route"));
        assert!(plural_only("box", "boxes"));
        assert!(!plural_only("florb", "FlorbSync"));

        let known: HashSet<String> = ["florbsync".into()].into_iter().collect();
        let secret = "sk-123456789012345678901234";
        let transcript = format!("check florb and {secret} and routes and already and ppm and 123");
        let pairs = vec![
            UnderstoodPair { heard: "florb".into(), meant: "FlorbSync".into() },
            UnderstoodPair { heard: secret.into(), meant: "SecretKey".into() },
            UnderstoodPair { heard: "ghost".into(), meant: "GhostTerm".into() },
            UnderstoodPair { heard: "ppm".into(), meant: "PPM".into() },
            UnderstoodPair { heard: "florb".into(), meant: "already".into() },
            UnderstoodPair { heard: "routes".into(), meant: "route".into() },
            UnderstoodPair { heard: "123".into(), meant: "456".into() },
            UnderstoodPair { heard: "florb".into(), meant: "A".repeat(41) },
        ];
        let (found, skipped) = chat_readings(&transcript, &pairs, &known);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].from, "florb");
        assert_eq!(found[0].to, "FlorbSync");
        assert_eq!(found[0].kind, "term");

        let reasons: Vec<Option<&str>> = skipped.iter().map(|s| s.reason).collect();
        assert_eq!(
            reasons,
            vec![
                Some("secret"),
                Some("not-in-transcript"),
                Some("case-only"),
                Some("already-spelled"),
                Some("plural-only"),
                Some("too-long"),
                Some("too-long"),
            ]
        );
        // Secret text is never echoed back in skip records.
        assert_eq!(skipped[0].from, "…");
        assert_eq!(skipped[0].to, "…");
    }

    #[test]
    fn tracker_follows_hints_turns_handles_migration_thinking_tool_use_overflow_and_running_guard() {
        let mut t = ChatLearningTracker::default();
        let now = 1_700_000_000_000i64;
        let msg = sample_voice_msg("check florb now", true);

        // Start turn on c1, stream thinking + subagent text (ignored) + real understood line, migrate to c1-new.
        assert!(t
            .on_lifecycle(
                &Lifecycle::UserMessage {
                    session_id: "c1".into(),
                    project_name: "voicedemo".into(),
                    text: msg.clone(),
                    origin: "ws".into(),
                    trace_origin: None,
                    image_count: 0,
                },
                now,
            )
            .is_none());
        // Queued message arriving while running must NOT overwrite follow state.
        assert!(t
            .on_lifecycle(
                &Lifecycle::UserMessage {
                    session_id: "c1".into(),
                    project_name: "voicedemo".into(),
                    text: sample_voice_msg("other words", true),
                    origin: "ws".into(),
                    trace_origin: None,
                    image_count: 0,
                },
                now + 10,
            )
            .is_none());
        t.on_lifecycle(&Lifecycle::Stream { session_id: "c1".into(), event: json!({"type": "thinking", "content": "ignored"}) }, now + 20);
        t.on_lifecycle(&Lifecycle::Stream { session_id: "c1".into(), event: json!({"type": "text", "content": "sub", "parentToolUseId": "p1"}) }, now + 25);
        t.on_lifecycle(&Lifecycle::Stream { session_id: "c1".into(), event: json!({"type": "text", "content": "Hiểu là: florb → "}) }, now + 30);
        t.on_lifecycle(&Lifecycle::Migrated { old_session_id: "c1".into(), new_session_id: "c1-new".into() }, now + 35);
        t.on_lifecycle(&Lifecycle::Stream { session_id: "c1-new".into(), event: json!({"type": "text", "content": "FlorbSync\nChecking."}) }, now + 40);
        assert_eq!(t.followed.get("c1-new").expect("c1-new followed").text, "Hiểu là: florb → FlorbSync");
        // turn_still_running=true must wait for final end.
        assert!(t
            .on_lifecycle(
                &Lifecycle::TurnEnded {
                    session_id: "c1-new".into(),
                    outcome: Outcome::Done,
                    final_text: None,
                    error: None,
                    cancelled_by: None,
                    turn_still_running: true,
                    origin: Some("ws".into()),
                    stop: None,
                },
                now + 45,
            )
            .is_none());
        let pending = t
            .on_lifecycle(
                &Lifecycle::TurnEnded {
                    session_id: "c1-new".into(),
                    outcome: Outcome::Done,
                    final_text: None,
                    error: None,
                    cancelled_by: None,
                    turn_still_running: false,
                    origin: Some("ws".into()),
                    stop: None,
                },
                now + 50,
            )
            .expect("must emit pending learning");
        assert_eq!(pending.project, "voicedemo");
        assert_eq!(pending.chat_id, "c1");
        assert_eq!(pending.transcript, "check florb now");
        assert_eq!(pending.pairs, vec![UnderstoodPair { heard: "florb".into(), meant: "FlorbSync".into() }]);

        // Message without <ppm-voice-hints-v1> or with trace_origin is not followed.
        t.on_lifecycle(
            &Lifecycle::UserMessage {
                session_id: "c2".into(),
                project_name: "voicedemo".into(),
                text: sample_voice_msg("check florb", false),
                origin: "ws".into(),
                trace_origin: None,
                image_count: 0,
            },
            now + 60,
        );
        t.on_lifecycle(&Lifecycle::Stream { session_id: "c2".into(), event: json!({"type": "text", "content": "Hiểu là: florb → FlorbSync\nOk"}) }, now + 65);
        assert!(t
            .on_lifecycle(
                &Lifecycle::TurnEnded {
                    session_id: "c2".into(),
                    outcome: Outcome::Done,
                    final_text: None,
                    error: None,
                    cancelled_by: None,
                    turn_still_running: false,
                    origin: Some("ws".into()),
                    stop: None,
                },
                now + 70,
            )
            .is_none());

        // Overflowed first line (>= 600 chars without newline) is dropped.
        t.on_lifecycle(
            &Lifecycle::UserMessage {
                session_id: "c3".into(),
                project_name: "voicedemo".into(),
                text: msg,
                origin: "telegram".into(),
                trace_origin: None,
                image_count: 0,
            },
            now + 80,
        );
        t.on_lifecycle(&Lifecycle::Stream { session_id: "c3".into(), event: json!({"type": "text", "content": format!("Hiểu là: florb → FlorbSync{}", " ".repeat(600))}) }, now + 85);
        assert!(t.followed.get("c3").is_some_and(|f| f.overflowed && f.text.is_empty()));
        assert!(t
            .on_lifecycle(
                &Lifecycle::TurnEnded {
                    session_id: "c3".into(),
                    outcome: Outcome::Done,
                    final_text: None,
                    error: None,
                    cancelled_by: None,
                    turn_still_running: false,
                    origin: Some("telegram".into()),
                    stop: None,
                },
                now + 90,
            )
            .is_none());

        // Large streamed chunk with newline retains ONLY the opening line in Followed.text (not the trailing body).
        let msg_big = sample_voice_msg("check florb now", true);
        t.on_lifecycle(
            &Lifecycle::UserMessage {
                session_id: "c4".into(),
                project_name: "voicedemo".into(),
                text: msg_big.clone(),
                origin: "ws".into(),
                trace_origin: None,
                image_count: 0,
            },
            now + 100,
        );
        t.on_lifecycle(&Lifecycle::Stream { session_id: "c4".into(), event: json!({"type": "text", "content": "\n  "}) }, now + 101);
        t.on_lifecycle(
            &Lifecycle::Stream {
                session_id: "c4".into(),
                event: json!({"type": "text", "content": format!("  Hiểu là: florb → FlorbSync\n\n{}", "body ".repeat(2000))}),
            },
            now + 102,
        );
        let kept = &t.followed.get("c4").expect("c4 followed").text;
        assert_eq!(kept, "Hiểu là: florb → FlorbSync");
        let pending_big = t
            .on_lifecycle(
                &Lifecycle::TurnEnded {
                    session_id: "c4".into(),
                    outcome: Outcome::Done,
                    final_text: None,
                    error: None,
                    cancelled_by: None,
                    turn_still_running: false,
                    origin: Some("ws".into()),
                    stop: None,
                },
                now + 105,
            )
            .expect("must still emit pending learning for opening line");
        assert_eq!(pending_big.pairs, vec![UnderstoodPair { heard: "florb".into(), meant: "FlorbSync".into() }]);

        // Opening line containing JS line separator U+2028 is treated as an ordinary answer (not learned).
        t.on_lifecycle(
            &Lifecycle::UserMessage {
                session_id: "c5".into(),
                project_name: "voicedemo".into(),
                text: msg_big,
                origin: "ws".into(),
                trace_origin: None,
                image_count: 0,
            },
            now + 110,
        );
        t.on_lifecycle(
            &Lifecycle::Stream {
                session_id: "c5".into(),
                event: json!({"type": "text", "content": "Understood as: florb → FlorbSync\u{2028}next\nOrdinary body."}),
            },
            now + 112,
        );
        assert!(t
            .on_lifecycle(
                &Lifecycle::TurnEnded {
                    session_id: "c5".into(),
                    outcome: Outcome::Done,
                    final_text: None,
                    error: None,
                    cancelled_by: None,
                    turn_still_running: false,
                    origin: Some("ws".into()),
                    stop: None,
                },
                now + 115,
            )
            .is_none());
    }

    #[test]
    fn learn_from_understood_dedups_same_chat_same_day_promotes_on_third_distinct_reading_and_respects_switches() {
        let tmp = tempfile::tempdir().unwrap();
        let mut db = crate::storage::open(tmp.path()).unwrap();
        let init_cfg = voice_settings::normalize(&json!({
            "enabled": true,
            "self_learning": true,
            "learn_from_chat": true,
            "projects": { "voicedemo": { "words": [], "learned": [] } }
        }));
        notifications::write(&db, "voice_message", &init_cfg).unwrap();

        let day1 = 1_764_648_000_000i64; // 2025-12-02T04:00:00.000Z
        let day2 = day1 + 24 * 60 * 60 * 1000;
        let pair = vec![UnderstoodPair { heard: "florb".into(), meant: "FlorbSync".into() }];

        // Reading 1 (chat-a, day 1) -> candidate hits=1, source="chat", chats=["chat-a@2025-12-02"].
        let r1 = learn_from_understood_in_db(&mut db, "voicedemo", "check florb", &pair, day1, Some("chat-a"), Some("UTC")).unwrap().unwrap();
        assert_eq!(r1[0].status, "learning");
        assert_eq!(r1[0].hits, Some(1));

        // Duplicate same chat same day -> skipped ("same-chat"), hits stays 1!
        let dup = learn_from_understood_in_db(&mut db, "voicedemo", "check florb again", &pair, day1 + 60_000, Some("chat-a"), Some("UTC")).unwrap().unwrap();
        assert_eq!(dup[0].status, "skipped");
        assert_eq!(dup[0].reason, Some("same-chat"));
        assert_eq!(dup[0].hits, Some(1));

        // Reading 2 (chat-b, day 1) -> candidate hits=2.
        let r2 = learn_from_understood_in_db(&mut db, "voicedemo", "check florb", &pair, day1 + 120_000, Some("chat-b"), Some("UTC")).unwrap().unwrap();
        assert_eq!(r2[0].status, "learning");
        assert_eq!(r2[0].hits, Some(2));
        let mid_cfg = voice_settings::read_config(&db);
        let cands = mid_cfg["projects"]["voicedemo"]["candidates"].as_array().unwrap();
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0]["source"], "chat");
        assert_eq!(cands[0]["chats"], json!(["chat-a@2025-12-02", "chat-b@2025-12-02"]));

        // Reading 3 (chat-a on DAY 2 -> new reading!) -> promoted to learned with source="chat", hits=3!
        let r3 = learn_from_understood_in_db(&mut db, "voicedemo", "check florb", &pair, day2, Some("chat-a"), Some("UTC")).unwrap().unwrap();
        assert_eq!(r3[0].status, "learned");
        assert_eq!(r3[0].hits, Some(3));
        let done_cfg = voice_settings::read_config(&db);
        assert!(done_cfg["projects"]["voicedemo"].get("candidates").is_none());
        let learned = done_cfg["projects"]["voicedemo"]["learned"].as_array().unwrap();
        assert_eq!(learned.len(), 1);
        assert_eq!(learned[0]["word"], "FlorbSync");
        assert_eq!(learned[0]["from"], "florb");
        assert_eq!(learned[0]["source"], "chat");
        assert_eq!(learned[0]["hits"], 3);

        // Turning learn_from_chat off stops counting cleanly.
        let mut off_cfg = done_cfg.clone();
        off_cfg["learn_from_chat"] = json!(false);
        notifications::write(&db, "voice_message", &off_cfg).unwrap();
        let pair2 = vec![UnderstoodPair { heard: "zork".into(), meant: "ZorkBus".into() }];
        let skipped_off = learn_from_understood_in_db(&mut db, "voicedemo", "check zork", &pair2, day2 + 1000, Some("chat-c"), Some("UTC")).unwrap();
        assert!(skipped_off.is_none());

        // Corrupt JSON row fails strictly without overwriting settings.
        db.execute("UPDATE settings SET value = '{broken' WHERE key = 'voice_message'", []).unwrap();
        assert!(learn_from_understood_in_db(&mut db, "voicedemo", "check zork", &pair2, day2 + 2000, Some("chat-c"), Some("UTC")).is_err());
        let raw: String = db.query_row("SELECT value FROM settings WHERE key = 'voice_message'", [], |r| r.get(0)).unwrap();
        assert_eq!(raw, "{broken");
    }
}
