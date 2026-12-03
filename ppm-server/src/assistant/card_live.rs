//! The card actions on this server's own database and chat engine: the card store with its announcements, the user's time
//! zone, the manager chat a card came from, and the chat engine behind `telegram::ports` (which delivers the words, answers
//! an approval a card mirrors, and learns that the user wrote).
use super::card_actions::{Cards, Chats, Env, Transition};
use super::card_followup;
use super::card_followup_tracker::{Expect, FollowupHandle};
use super::card_forward::{ForwardEnv, ForwardTarget, LiveForward};
use super::card_images::{write_reply_images, ValidImage, WrittenImage};
use super::card_store;
use super::telegram::ports::{self, BoxFut, DeliverWords, Delivered, Image, SendRequest};
use crate::{api, Server};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

const MAX_NOTES: usize = 30;

fn notes() -> &'static Mutex<HashMap<String, Vec<String>>> {
    static NOTES: OnceLock<Mutex<HashMap<String, Vec<String>>>> = OnceLock::new();
    NOTES.get_or_init(Default::default)
}

/// One line of news for the main Assistant session's next turn (TS `noteCardAnswered`): the user answered a card
/// themselves, and PPM forwarded it.
pub fn note_card_answered(session_id: &str, line: &str) {
    let mut all = notes().lock().unwrap();
    let list = all.entry(session_id.to_owned()).or_default();
    list.push(line.to_owned());
    if list.len() > MAX_NOTES {
        list.drain(..list.len() - MAX_NOTES);
    }
}

/// The shared-context entry for this session's turn, once; `None` when there is no news (TS `takeCardAnswerNotes`).
pub fn take_card_answer_notes(session_id: &str) -> Option<String> {
    let list = notes().lock().unwrap().remove(session_id).filter(|l| !l.is_empty())?;
    let lines: Vec<String> = list.iter().map(|l| format!("- {l}")).collect();
    Some(format!("Cards the user answered themselves since your last turn (written by PPM; nothing to do unless asked):\n{}", lines.join("\n")))
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// The card actions' view of this server. `zone` is the user's saved time zone, read once per request.
#[derive(Clone)]
pub struct Live {
    pub s: Server,
    pub zone: Option<String>,
}

impl Live {
    /// Reads the saved time zone and builds the view.
    pub async fn open(s: Server) -> Self {
        let zone = api::db(s.clone(), |db| {
            let stored: Option<String> = rusqlite::OptionalExtension::optional(db.query_row("SELECT value FROM settings WHERE key='assistant'", [], |r| r.get(0)))?;
            Ok(stored.and_then(|raw| serde_json::from_str::<Value>(&raw).ok()).and_then(|v| v["timezone"].as_str().map(str::to_owned)))
        })
        .await
        .ok()
        .flatten();
        Self { s, zone }
    }

    pub fn forward(&self) -> LiveForward {
        LiveForward(Arc::new(self.clone()))
    }
}

impl Cards for Live {
    fn get(&self, id: &str) -> BoxFut<Option<Value>> {
        let (s, id) = (self.s.clone(), id.to_owned());
        Box::pin(async move { api::db(s, move |db| Ok(card_store::read(db, &id)?)).await.ok().flatten() })
    }

    fn transition(&self, id: &str, to: &'static str, answer: Option<Value>) -> BoxFut<Transition> {
        let (s, id) = (self.s.clone(), id.to_owned());
        Box::pin(async move {
            let now = now_ms();
            let moved = api::db(s.clone(), move |db| Ok(card_store::cas(db, &id, "open", to, answer.as_ref(), now)?)).await;
            let Ok(moved) = moved else { return Transition { ok: false, card: None } };
            if let (true, Some(card)) = (moved.ok, &moved.card) {
                card_store::announce(&s, card, moved.waiting_moved, "changed").await;
            }
            Transition { ok: moved.ok, card: moved.card }
        })
    }

    fn reopen(&self, id: &str, note: Option<&str>) -> BoxFut<bool> {
        let (s, id, note) = (self.s.clone(), id.to_owned(), note.map(str::to_owned));
        Box::pin(async move {
            let now = now_ms();
            let moved = api::db(s.clone(), move |db| Ok(card_store::reopen(db, &id, note.as_deref(), now)?)).await;
            let Ok(moved) = moved else { return false };
            if let (true, Some(card)) = (moved.ok, &moved.card) {
                card_store::announce(&s, card, moved.waiting_moved, "changed").await;
            }
            moved.ok
        })
    }

    fn amend_answer(&self, id: &str, patch: Value) -> BoxFut<bool> {
        let (s, id) = (self.s.clone(), id.to_owned());
        Box::pin(async move {
            let now = now_ms();
            api::db(s, move |db| Ok(card_store::amend_answer(db, &id, &patch, now)?)).await.unwrap_or(false)
        })
    }

    fn restore(&self, id: &str) -> BoxFut<Transition> {
        let (s, id) = (self.s.clone(), id.to_owned());
        Box::pin(async move {
            let now = now_ms();
            let moved = api::db(s.clone(), move |db| Ok(card_store::restore(db, &id, now)?)).await;
            let Ok(moved) = moved else { return Transition { ok: false, card: None } };
            if let (true, Some(card)) = (moved.ok, &moved.card) {
                card_store::announce(&s, card, moved.waiting_moved, "restored").await;
            }
            Transition { ok: moved.ok, card: moved.card }
        })
    }
}

impl Env for Live {
    fn now(&self) -> i64 {
        now_ms()
    }
    fn zone(&self) -> Option<String> {
        self.zone.clone()
    }
}

impl Chats for Live {
    fn answer_approval(&self, session_id: &str, request_id: &str, answer: &Value, by: &'static str) -> BoxFut<Option<String>> {
        let server = self.s.clone();
        let session_id = session_id.to_owned();
        let request_id = request_id.to_owned();
        let answer = answer.clone();
        Box::pin(async move {
            super::chat_control::answer_approval_on_server(&server, &session_id, &request_id, &answer, by).await
        })
    }
}

impl ForwardEnv for Live {
    fn now(&self) -> i64 {
        now_ms()
    }

    fn manager_target(&self, card: &Value) -> BoxFut<Option<ForwardTarget>> {
        let (s, card) = (self.s.clone(), card.clone());
        Box::pin(async move {
            let (Some(session), Some(key)) = (card["sessionId"].as_str().map(str::to_owned), card["projectKey"].as_str().map(str::to_owned)) else { return None };
            let name = card["projectName"].as_str().map(str::to_owned);
            api::db(s, move |db| {
                let project: Option<(String, String)> = rusqlite::OptionalExtension::optional(db.query_row("SELECT name,path FROM projects WHERE path=?", [&key], |r| Ok((r.get(0)?, r.get(1)?))))?;
                let manager: Option<(String, String)> = rusqlite::OptionalExtension::optional(db.query_row("SELECT project_path,provider_id FROM manager_chats WHERE project_key=?", [&key], |r| Ok((r.get(0)?, r.get(1)?))))?;
                let path = project.as_ref().map(|p| p.1.clone()).or(manager.as_ref().map(|m| m.0.clone()));
                Ok(path.map(|project_path| ForwardTarget {
                    // The id a session goes by now: this server never renames one, so it is the card's own.
                    session_id: session,
                    provider_id: manager.map(|m| m.1).unwrap_or_else(|| "claude".into()),
                    project_name: project.map(|p| p.0).or(name).unwrap_or_else(|| "project".into()),
                    project_path,
                }))
            })
            .await
            .ok()
            .flatten()
        })
    }

    fn deliver(&self, words: DeliverWords) -> BoxFut<Result<Delivered, String>> {
        match ports::get() {
            Some(p) => p.control.deliver_user_words(words),
            None => Box::pin(async { Err("PPM's chat service is not running".to_owned()) }),
        }
    }

    fn send_to_assistant(&self, text: String, card: Value, images: Vec<Image>) -> BoxFut<Result<(), String>> {
        let s = self.s.clone();
        Box::pin(async move {
            let Some(p) = ports::get() else { return Err("There is no main Assistant session to send it to.".to_owned()) };
            let scrubber = s.vault.scrubber.clone();
            let main = api::db(s, |db| {
                let Some(id) = super::sessions::main_id(db)? else {
                    return Ok(None);
                };
                let provider = super::sessions::resolve_assistant(db, &id)?
                    .map(|(_, _, p)| p)
                    .unwrap_or_else(|| "claude".to_owned());
                Ok(Some((id, provider)))
            })
            .await
            .ok()
            .flatten();
            let Some((session_id, provider_id)) = main else { return Err("There is no main Assistant session to send it to.".to_owned()) };
            let reply_to = (!card.is_null()).then(|| {
                super::telegram::reply_quote::card_reply_reference(&card, &session_id, &provider_id, Some(&scrubber))
            });
            p.control
                .send_user_message(SendRequest { session_id, text, origin: "telegram", provider_id, images, reply_to })
                .await
                .map(|_| ())
        })
    }

    fn user_wrote(&self, session_id: &str) {
        if let Some(p) = ports::get() {
            p.control.user_wrote(session_id);
        }
    }

    fn main_session(&self) -> BoxFut<Option<String>> {
        let s = self.s.clone();
        Box::pin(async move { api::db(s, |db| Ok(super::sessions::main_id(db)?)).await.ok().flatten() })
    }

    fn note(&self, main_session: &str, line: &str) {
        note_card_answered(main_session, line);
    }

    fn trace(&self, session_id: &str, provider_id: &str, payload: Value) {
        if let Some(p) = ports::get() {
            p.control.server_trace(session_id, provider_id, "user_words_forwarded", &payload);
        }
    }

    fn write_images(&self, images: &[ValidImage]) -> std::io::Result<Vec<WrittenImage>> {
        write_reply_images(images, &self.s.home.join("uploads"))
    }

    fn discard_images(&self, paths: &[PathBuf]) {
        for p in paths {
            let _ = std::fs::remove_file(p);
        }
    }

    fn expect_followup(&self, input: Expect) -> Option<FollowupHandle> {
        Some(card_followup::tracker()?.expect(input))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_main_session_hears_about_answered_cards_once() {
        note_card_answered("main-note-test", "The user answered the done card X.");
        note_card_answered("main-note-test", "The user gave their OK on the Y.");
        let text = take_card_answer_notes("main-note-test").unwrap();
        assert!(text.starts_with("Cards the user answered themselves since your last turn (written by PPM; nothing to do unless asked):\n- The user answered the done card X.\n- The user gave"));
        assert!(take_card_answer_notes("main-note-test").is_none());
    }

    #[test]
    fn only_the_newest_thirty_notes_are_kept() {
        for n in 0..35 {
            note_card_answered("main-note-cap", &format!("n{n}"));
        }
        let text = take_card_answer_notes("main-note-cap").unwrap();
        assert!(!text.contains("- n4\n") && text.contains("- n5\n") && text.ends_with("- n34"));
    }
}
