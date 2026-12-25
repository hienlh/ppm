//! The card actions on this server's own database and chat engine: the card store with its announcements, the user's time
//! zone, the manager chat a card came from, and the chat engine behind `telegram::ports` (which delivers the words, answers
//! an approval a card mirrors, and learns that the user wrote).
use super::card_actions::{Cards, Chats, Env, Transition};
use super::card_followup;
use super::card_followup_tracker::{Expect, FollowupHandle};
use super::card_forward::{ForwardEnv, ForwardTarget, LiveForward};
use super::card_notes::{note_card_answered, CardAnswerNote};
use super::card_images::{write_reply_images, ValidImage, WrittenImage};
use super::card_store;
use super::telegram::ports::{self, BoxFut, DeliverWords, Delivered, Image, SendRequest};
use crate::{api, Server};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;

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
    fn dismiss_closed(&self, id: &str) -> BoxFut<Result<Transition, super::card_actions::Fail>> {
        let (s,id)=(self.s.clone(),id.to_owned());
        Box::pin(async move {
            let moved=api::db(s.clone(),move |db| Ok(card_store::dismiss_closed(db,&id,now_ms())?)).await;
            let (moved,changed)=moved.map_err(|_| super::card_actions::Fail {status:500,error:"Could not clear this card. Please try again.".into(),card:None,question:None})?;
            if let (true,Some(card))=(changed,&moved.card) {
                card_store::announce(&s,card,false,"changed").await;
            }
            Ok(Transition {ok:moved.ok,card:moved.card})
        })
    }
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
            let card_id = id.clone();
            let changed = api::db(s.clone(), move |db| Ok(card_store::amend_answer(db, &id, &patch, now)?)).await.unwrap_or(false);
            if changed { super::card_reply_service::announce(&s, &card_id).await; }
            changed
        })
    }

    fn mark_asked(&self, id: &str) -> BoxFut<bool> {
        let (s, id) = (self.s.clone(), id.to_owned());
        Box::pin(async move {
            let now = now_ms();
            let card_id = id.clone();
            let marked = api::db(s.clone(), move |db| Ok(super::card_question_reply::mark_asked(db, &id, now)?)).await.unwrap_or(false);
            if marked {
                // Screens only: nothing about the card changed for the phone, which gets the answer under it.
                if let Some(card) = api::db(s.clone(), move |db| Ok(card_store::read(db, &card_id)?)).await.ok().flatten() {
                    card_store::announce_screens(&s, &card, false).await;
                }
            }
            marked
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
    fn uploads(&self) -> Option<std::path::PathBuf> {
        Some(super::telegram::documents::uploads_dir(&self.s.home))
    }
    fn setting_now(&self, key: &str) -> Option<Value> {
        let db = crate::storage::open_known(&self.s.home, Some(self.s.db_id)).ok()?;
        match super::settings_entries::lookup(&db, key) {
            super::settings_catalog::Lookup::Setting(entry) => Some((entry.read)(&db)),
            _ => None,
        }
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
                let project = project_for_key(db, &key)?;
                let manager: Option<(String, String)> = rusqlite::OptionalExtension::optional(db.query_row("SELECT project_path,provider_id FROM manager_chats WHERE project_key=?", [&key], |r| Ok((r.get(0)?, r.get(1)?))))?;
                let path = project.as_ref().map(|p| p.1.clone()).or(manager.as_ref().map(|m| m.0.clone()));
                Ok(path.map(|project_path| ForwardTarget {
                    session_id: crate::basic::sessions::live_id(db, &session),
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

    fn send_to_assistant(&self, text: String, card: Value, images: Vec<Image>, files: Vec<std::path::PathBuf>) -> BoxFut<Result<(), String>> {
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
                .send_user_message(SendRequest { session_id, text, origin: "telegram", provider_id, images, reply_to, files, recent_context: None })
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

    fn note(&self, main_session: &str, note: CardAnswerNote) {
        note_card_answered(main_session, note);
    }

    fn unnote(&self, main_session: &str, note: &CardAnswerNote) {
        crate::assistant::card_notes::acknowledge_card_answer_notes(main_session, std::slice::from_ref(note));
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

    fn record_request(&self, input: &Expect) -> Result<(), String> {
        let db = crate::storage::open_known(&self.s.home, Some(self.s.db_id)).map_err(|_| "Could not store the reply request")?;
        let origin = match &input.origin {
            super::card_followup_tracker::Origin::Ppm => serde_json::json!({"channel":"ppm"}),
            super::card_followup_tracker::Origin::Telegram {chat_id,reply_to,message_id} => serde_json::json!({"channel":"telegram","chatId":chat_id,"replyTo":reply_to,"messageId":message_id}),
        };
        let text = self.s.vault.scrubber.scrub(input.reply.as_deref().unwrap_or(""),None);
        super::card_reply_requests::create(&db,&input.card_id,&input.client_message_id,&input.session_id,&origin,&text,now_ms())
            .map_err(|_|"Could not store the reply request".to_owned())
    }
    fn request_delivered(&self, id: &str, delivered: bool) {
        if let Ok(db) = crate::storage::open_known(&self.s.home,Some(self.s.db_id)) {
            let _ = super::card_reply_requests::delivery(&db,id,delivered,now_ms());
            if let Ok(card) = db.query_row("SELECT card_id FROM assistant_card_replies WHERE id=?",[id],|r|r.get::<_,String>(0)) {
                let s=self.s.clone(); tokio::spawn(async move { super::card_reply_service::announce(&s,&card).await; });
            }
        }
    }
    fn expect_followup(&self, input: Expect) -> Option<FollowupHandle> {
        Some(card_followup::tracker()?.expect(input))
    }
}


/// The registered project a card's key names: its name and its path as `projects` spells it. TS's `projectKey` lowers
/// the case of a Windows path, so a manager imported from TS keeps `c:\\users\\pc\\ppm` while `projects` says
/// `C:\\Users\\PC\\ppm`. An exact match wins; otherwise the one project whose path differs only in case or in its
/// separators. Without this, answering such a manager's card found no project, the delivery refused the words, and the
/// route answered 502.
pub(crate) fn project_for_key(db: &rusqlite::Connection, key: &str) -> rusqlite::Result<Option<(String, String)>> {
    use rusqlite::OptionalExtension;
    if let Some(found) = db.query_row("SELECT name,path FROM projects WHERE path=?", [key], |r| Ok((r.get(0)?, r.get(1)?))).optional()? {
        return Ok(Some(found));
    }
    let fold = |s: &str| s.replace('/', "\\").trim_end_matches('\\').to_lowercase();
    let wanted = fold(key);
    let mut q = db.prepare("SELECT name,path FROM projects")?;
    let all = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    let mut same: Vec<(String, String)> = all.into_iter().filter(|(_, path)| fold(path) == wanted).collect();
    Ok(if same.len() == 1 { same.pop() } else { None })
}

#[cfg(test)]
mod project_for_key_tests {
    use super::project_for_key;

    fn db() -> rusqlite::Connection {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE projects(name TEXT, path TEXT);
             INSERT INTO projects VALUES('ppm','C:\\Users\\PC\\ppm'),('web','/Users/me/Web'),('a','/x/Dup'),('b','/x/dup');",
        )
        .unwrap();
        db
    }

    #[test]
    fn a_key_imported_from_ts_finds_its_project_whatever_its_case() {
        let db = db();
        let found = |k: &str| project_for_key(&db, k).unwrap().map(|(n, _)| n);
        assert_eq!(found("C:\\Users\\PC\\ppm").as_deref(), Some("ppm"));
        assert_eq!(found("c:\\users\\pc\\ppm").as_deref(), Some("ppm"));
        assert_eq!(found("c:/users/pc/ppm/").as_deref(), Some("ppm"));
        assert_eq!(found("/users/me/web").as_deref(), Some("web"));
        // The path answered is the one `projects` keeps, which the delivery compares against.
        assert_eq!(project_for_key(&db, "c:\\users\\pc\\ppm").unwrap().unwrap().1, "C:\\Users\\PC\\ppm");
    }

    #[test]
    fn an_exact_key_wins_and_a_case_only_tie_names_no_project() {
        let db = db();
        assert_eq!(project_for_key(&db, "/x/dup").unwrap().map(|(n, _)| n).as_deref(), Some("b"));
        assert_eq!(project_for_key(&db, "/X/DUP").unwrap(), None);
        assert_eq!(project_for_key(&db, "/nowhere").unwrap(), None);
    }
}
