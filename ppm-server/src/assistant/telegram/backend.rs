//! What the bridge's routing needs from PPM's own state, behind one trait so a unit test runs the whole inbound path
//! with no server: who may talk, which session a chat talks to, the session list, the quiet switch. The production
//! implementation reads the same database the routes do.
use super::{access, binding, connect, ports::BoxFut, redact::redact_for_telegram, settings};
use crate::{assistant::sessions, notifications, Server};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};

#[derive(Clone, Debug, PartialEq)]
pub struct Bound {
    pub session_id: String,
    pub provider_id: String,
}

#[derive(Clone, Debug)]
pub struct SessionRow {
    pub id: String,
    pub title: String,
    pub provider_id: String,
}

pub trait Backend: Send + Sync {
    /// A tapped connect link connects the chat itself, so it is asked before any access check.
    fn connect(&self, token: &str, message: &Value) -> BoxFut<bool>;
    fn check_access(&self, chat: &Value, from: &Value) -> Result<(), access::Refusal>;
    fn can_send(&self, chat_id: &str) -> bool;
    fn reachable_chat_ids(&self) -> Vec<String>;
    /// The connected chats bound to this session now.
    fn chats_for(&self, session_id: &str) -> Vec<String>;
    fn bound(&self, chat_id: &str) -> Option<Bound>;
    /// The chat's session; for a chat with none, the main Assistant session, else a new one.
    fn ensure_bound(&self, chat_id: &str) -> BoxFut<Result<Bound, String>>;
    fn new_session(&self, chat_id: &str, provider: Option<&str>) -> BoxFut<Result<Bound, String>>;
    /// Binds the chat to `session_id`; the name it goes by.
    fn switch(&self, chat_id: &str, session_id: &str) -> Result<String, String>;
    /// The newest Assistant sessions across every provider that runs them, newest first.
    fn recent_sessions(&self, limit: usize) -> Vec<SessionRow>;
    fn provider_ids(&self) -> Vec<String>;
    fn provider_name(&self, id: &str) -> String;
    fn quiet(&self) -> bool;
    /// Settings → Assistant → Telegram: name the tools a turn ran.
    fn show_tool_calls(&self) -> bool {
        true
    }
    fn set_quiet(&self, on: bool) -> Result<bool, String>;
    fn debounce_ms(&self) -> u64;
    fn assistant_name(&self) -> String;
    /// The time zone saved in the Assistant's settings: a card's expiry is shown as a clock in it.
    fn assistant_zone(&self) -> Option<String> {
        None
    }
    /// Whether the Assistant's quiet hours are on now.
    fn in_quiet_hours(&self) -> bool {
        false
    }
    fn org_enabled(&self) -> bool;
    fn reminder_sentence(&self) -> String;
    fn status_html(&self) -> BoxFut<String>;
}

/// `via` is the bridge's own client: a connect link answered while the bridge reads the bot is answered through it.
pub struct ServerBackend(pub Server, pub Option<std::sync::Arc<super::client::Client>>);

impl ServerBackend {
    fn db(&self) -> Result<Connection, String> {
        crate::storage::open_known(&self.0.home, Some(self.0.db_id)).map_err(|e| e.to_string())
    }
    fn with<T>(&self, default: T, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> T {
        match self.db().map_err(|e| e.to_string()).and_then(|db| f(&db).map_err(|e| e.to_string())) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("[telegram] database read failed: {e}");
                default
            }
        }
    }
    fn providers(&self) -> Vec<(String, String)> {
        crate::chat::prepare::available()
            .as_array()
            .into_iter()
            .flatten()
            .filter(|p| p["supportsAssistantSessions"] == true)
            .filter_map(|p| Some((p["id"].as_str()?.to_owned(), p["name"].as_str().unwrap_or_default().to_owned())))
            .collect()
    }
    /// The provider a session the bridge creates runs on: the Assistant's default, else the first that can.
    fn provider_for(&self, asked: Option<&str>) -> Result<String, String> {
        let all = self.providers();
        if let Some(a) = asked {
            return if all.iter().any(|(id, _)| id == a) { Ok(a.to_owned()) } else { Err(format!("\"{a}\" cannot run PPM Assistant sessions")) };
        }
        let preferred = self.with(None, |db| Ok(notifications::read(db, "assistant").and_then(|v| v["default_provider"].as_str().map(str::to_owned))));
        if let Some(p) = preferred.filter(|p| all.iter().any(|(id, _)| id == p)) {
            return Ok(p);
        }
        all.into_iter().next().map(|(id, _)| id).ok_or_else(|| "No AI provider here can run PPM Assistant sessions".into())
    }
    fn bind(&self, chat_id: &str, session_id: &str) -> Result<Bound, String> {
        let db = self.db()?;
        let now = jiff::Timestamp::now().as_millisecond();
        let b = binding::bind_chat(&db, chat_id, session_id, now).map_err(|e| e.1)?;
        binding::announce(&self.0, &b.chat_id, Some(&b.session_id), Some(&b.provider_id));
        Ok(Bound { session_id: b.session_id, provider_id: b.provider_id })
    }
}

impl Backend for ServerBackend {
    fn connect(&self, token: &str, message: &Value) -> BoxFut<bool> {
        let (s, token, message) = (self.0.clone(), token.to_owned(), message.clone());
        let via = self.1.clone();
        Box::pin(async move { connect::handle_message_via(&s, &token, &message, via.as_deref()).await })
    }
    fn check_access(&self, chat: &Value, from: &Value) -> Result<(), access::Refusal> {
        self.with(Err(access::Refusal::NotConnected), |db| access::check_access(db, chat, from))
    }
    fn can_send(&self, chat_id: &str) -> bool {
        self.with(false, |db| access::can_send_to(db, chat_id))
    }
    fn reachable_chat_ids(&self) -> Vec<String> {
        self.with(vec![], |db| Ok(access::reachable_chats(db)?.into_iter().map(|c| c.chat_id).collect()))
    }
    fn chats_for(&self, session_id: &str) -> Vec<String> {
        self.with(vec![], |db| Ok(binding::chats_bound_to(db, session_id)?.into_iter().filter(|c| access::can_send_to(db, c).unwrap_or(false)).collect()))
    }
    fn bound(&self, chat_id: &str) -> Option<Bound> {
        self.with(None, |db| Ok(binding::bound_session(db, chat_id)?.map(|b| Bound { session_id: b.session_id, provider_id: b.provider_id })))
    }
    fn ensure_bound(&self, chat_id: &str) -> BoxFut<Result<Bound, String>> {
        if let Some(b) = self.bound(chat_id) {
            return Box::pin(async move { Ok(b) });
        }
        let main = self.with(None, |db| Ok(sessions::main_id(db).ok().flatten()));
        if let Some(main) = main {
            let r = self.bind(chat_id, &main);
            return Box::pin(async move { r });
        }
        self.new_session(chat_id, None)
    }
    fn new_session(&self, chat_id: &str, provider: Option<&str>) -> BoxFut<Result<Bound, String>> {
        let me = ServerBackend(self.0.clone(), None);
        let (chat, asked) = (chat_id.to_owned(), provider.map(str::to_owned));
        Box::pin(async move {
            if !me.can_send(&chat) {
                return Err("That Telegram chat is not connected".into());
            }
            let provider = me.provider_for(asked.as_deref())?;
            let (_, created) = sessions::create(me.0.clone(), "New Chat".into(), provider).await.map_err(|e| e.1)?;
            let id = created.0["id"].as_str().unwrap_or_default().to_owned();
            let _ = me.0.events.send(json!({"type":"sessions:list_changed","projectName":sessions::PROJECT}).to_string());
            me.bind(&chat, &id)
        })
    }
    fn switch(&self, chat_id: &str, session_id: &str) -> Result<String, String> {
        let bound = self.bind(chat_id, session_id)?;
        let title = self.with(None, |db| {
            Ok(binding::session_title(db, &bound.session_id)?.or(db
                .query_row("SELECT title FROM assistant_sessions WHERE id=?", [&bound.session_id], |r| r.get::<_, String>(0))
                .optional()?))
        });
        Ok(title.map(|t| redact_for_telegram(&t)).filter(|t| !t.is_empty()).unwrap_or_else(|| "that conversation".into()))
    }
    fn recent_sessions(&self, limit: usize) -> Vec<SessionRow> {
        self.with(vec![], |db| {
            let mut st = db.prepare(
                "SELECT s.id, s.provider, coalesce(nullif((SELECT title FROM session_titles WHERE session_id=s.id),''), s.title)
                 FROM assistant_sessions s ORDER BY s.created DESC, s.rowid DESC LIMIT ?",
            )?;
            let rows = st
                .query_map([limit as i64], |r| Ok(SessionRow { id: r.get(0)?, provider_id: r.get(1)?, title: r.get(2)? }))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }
    fn provider_ids(&self) -> Vec<String> {
        self.providers().into_iter().map(|(id, _)| id).collect()
    }
    fn provider_name(&self, id: &str) -> String {
        self.providers().into_iter().find(|(p, _)| p == id).map(|(_, n)| n).filter(|n| !n.is_empty()).unwrap_or_else(|| id.to_owned())
    }
    fn quiet(&self) -> bool {
        self.with(true, |db| Ok(super::quiet_while_in_ppm(db)))
    }
    fn set_quiet(&self, on: bool) -> Result<bool, String> {
        let db = self.db()?;
        let mut updated = settings::config(&db);
        updated["quiet_while_in_ppm"] = json!(on);
        notifications::write(&db, "clawbot", &updated).map_err(|e| e.to_string())?;
        let _ = self.0.events.send(json!({"type":settings::QUIET_CHANGED_EVENT,"on":on}).to_string());
        Ok(on)
    }
    fn show_tool_calls(&self) -> bool {
        self.with(true, |db| Ok(settings::config(db)["show_tool_calls"] != false))
    }
    fn debounce_ms(&self) -> u64 {
        self.with(2000, |db| Ok(settings::config(db)["debounce_ms"].as_u64().unwrap_or(2000)))
    }
    fn assistant_name(&self) -> String {
        self.with("PPM Assistant".into(), |db| {
            let name = notifications::read(db, "assistant").and_then(|v| v["persona"]["name"].as_str().map(str::to_owned)).unwrap_or_default();
            Ok(if name.is_empty() { "PPM Assistant".into() } else { name })
        })
    }
    fn assistant_zone(&self) -> Option<String> {
        self.with(None, |db| Ok(notifications::read(db, "assistant").and_then(|v| v["timezone"].as_str().map(str::to_owned))))
    }
    fn in_quiet_hours(&self) -> bool {
        self.with(false, |db| {
            let settings = notifications::read(db, "assistant").unwrap_or(Value::Null);
            let quiet = crate::assistant::quiet_hours::Quiet::from_settings(&settings);
            Ok(crate::assistant::quiet_hours::in_quiet(jiff::Timestamp::now().as_millisecond(), &quiet, settings["timezone"].as_str()))
        })
    }
    fn org_enabled(&self) -> bool {
        self.with(false, |db| {
            db.query_row("SELECT coalesce((SELECT json_extract(value,'$.enabled') FROM settings WHERE key='agent_org'),0)", [], |r| r.get(0))
        })
    }
    fn reminder_sentence(&self) -> String {
        let c = self.with(json!({}), |db| Ok(settings::config(db)));
        let minutes = c["card_reminder_minutes"].as_i64().unwrap_or(5);
        if c["card_reminders"] == false {
            "Card reminders are off in Settings: a card sent without a sound is not reminded about.".into()
        } else {
            format!("A card left unanswered for {minutes} minute{} gets one reminder with a sound.", if minutes == 1 { "" } else { "s" })
        }
    }
    fn status_html(&self) -> BoxFut<String> {
        let s = self.0.clone();
        Box::pin(async move {
            const STATUS_MAX_CARDS: usize = 5;
            const TITLE_MAX: usize = 60;
            let open_cards = crate::api::db(s, |db| {
                let mut stmt = db.prepare(
                    "SELECT c.*,p.name AS project_name FROM assistant_cards c LEFT JOIN projects p ON p.path=c.project_key
                      WHERE c.status='open' AND c.kind IN ('needs_decision','urgent','approval','question','rules_change','budget')
                      ORDER BY c.created_at, c.rowid",
                )?;
                let rows = stmt
                    .query_map([], crate::assistant::cards::render)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
            .unwrap_or_default();
            if open_cards.is_empty() {
                return "Nothing needs you today: no card is open, and no chat is waiting, running or finished since midnight.".into();
            }
            let kind_text = |kind: &str| match kind {
                "needs_decision" => "needs your decision",
                "urgent" => "urgent",
                "approval" => "waiting for your approval",
                "question" => "waiting for your answer",
                "rules_change" => "a rules change to approve",
                "budget" => "the Assistant paused",
                _ => "waiting for you",
            };
            let mut lines = vec!["<b>Waiting on you in the PPM Assistant</b>".to_owned(), String::new()];
            for card in open_cards.iter().take(STATUS_MAX_CARDS) {
                let title = crate::notifications::format::truncate_text(
                    &redact_for_telegram(card["title"].as_str().unwrap_or("")),
                    TITLE_MAX,
                );
                let project = card["projectName"]
                    .as_str()
                    .filter(|p| !p.is_empty())
                    .map(|p| format!(" · {}", crate::notifications::escape_html(&redact_for_telegram(p))))
                    .unwrap_or_default();
                let kind = kind_text(card["kind"].as_str().unwrap_or(""));
                lines.push(format!(
                    "📌 <b>{}</b>{project} — {kind}",
                    crate::notifications::escape_html(&title)
                ));
            }
            if open_cards.len() > STATUS_MAX_CARDS {
                lines.push(format!(
                    "<i>{} more cards in the PPM Assistant.</i>",
                    open_cards.len() - STATUS_MAX_CARDS
                ));
            }
            lines.push(String::new());
            let home = format!("http://localhost:{}/", crate::notifications::port());
            lines.push(format!(
                "{}: {}",
                crate::notifications::escape_html(super::followup_format::OPEN_IN_PPM),
                crate::notifications::escape_html(&home)
            ));
            lines.join("\n").trim().to_owned()
        })
    }
}
