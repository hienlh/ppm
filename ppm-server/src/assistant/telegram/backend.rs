//! What the bridge's routing needs from PPM's own state, behind one trait so a unit test runs the whole inbound path
//! with no server: who may talk, which session a chat talks to, the session list, the quiet switch. The production
//! implementation reads the same database the routes do.
use super::{access, approval_cards::Relayed, binding, connect, ports::BoxFut, redact::redact_for_telegram, settings};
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

pub struct StatusReply {
    pub html: String,
    pub cards: Vec<Relayed>,
}

pub trait Backend: Send + Sync {
    fn unread_reports(&self, _project: Option<&str>) -> Result<Vec<Value>, String> { Ok(vec![]) }
    fn waiting_base(&self) -> Option<String> { None }
    fn dismiss_report(&self, _id: &str) -> BoxFut<Result<(), String>> {
        Box::pin(async { Err("Reports are unavailable".into()) })
    }
    /// The times a card can be snoozed to now ("⏰ Later"), as `card_snooze_choices` offers them.
    fn snooze_choices(&self, _id: &str) -> BoxFut<Result<Vec<Value>, String>> {
        Box::pin(async { Err("Snooze is unavailable".into()) })
    }
    /// Snoozes a card to one of those times. `past_deadline` is set only by a button drawn as "after expiry": pressing it
    /// is the confirmation; any other time that now falls after the deadline is refused.
    fn snooze_card(&self, _id: &str, _choice: &str, _rev: Option<i64>, _past_deadline: bool) -> BoxFut<Result<Value, String>> {
        Box::pin(async { Err("Snooze is unavailable".into()) })
    }
    /// Show now: the card waits again at once.
    fn unsnooze_card(&self, _id: &str) -> BoxFut<Result<Value, String>> {
        Box::pin(async { Err("Snooze is unavailable".into()) })
    }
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
    fn status_reply(&self) -> BoxFut<StatusReply> {
        let fut = self.status_html();
        Box::pin(async move { StatusReply { html: fut.await, cards: vec![] } })
    }
}

/// `via` is the bridge's own client: a connect link answered while the bridge reads the bot is answered through it.
pub struct ServerBackend(pub Server, pub Option<std::sync::Arc<super::client::Client>>);

impl ServerBackend {
    fn db(&self) -> Result<crate::storage::Db, String> {
        crate::storage::open_known(&self.0.home, Some(self.0.db_id)).map_err(|e| e.to_string())
    }
    fn with<T>(&self, default: T, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> T {
        match self.db().map_err(|e| e.to_string()).and_then(|db| f(&db).map_err(|e| e.to_string())) {
            Ok(v) => v,
            Err(e) => {
                log_warn!("telegram", "database read failed: {e}");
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
    fn unread_reports(&self, project: Option<&str>) -> Result<Vec<Value>, String> {
        let db = self.db()?;
        let rows = crate::assistant::report_cleanup::list_waiting(&db, jiff::Timestamp::now().as_millisecond(), false).map_err(|e| e.to_string())?;
        Ok(rows.into_iter().filter(|c| crate::assistant::cards::is_report_kind(c["kind"].as_str().unwrap_or_default())
            && project.is_none_or(|p| c["projectName"].as_str() == Some(p))).collect())
    }
    fn waiting_base(&self) -> Option<String> { Some(notifications::cached_link_base(&self.0)) }
    fn dismiss_report(&self, id: &str) -> BoxFut<Result<(), String>> {
        let (server, id) = (self.0.clone(), id.to_owned());
        Box::pin(async move {
            use crate::assistant::card_actions::Cards;
            let live = crate::assistant::card_live::Live::open(server).await;
            let card = live.get(&id).await.ok_or("Report no longer available")?;
            if !crate::assistant::cards::is_report_kind(card["kind"].as_str().unwrap_or_default()) { return Err("Not a report".into()); }
            crate::assistant::card_actions::dismiss_card(&id, &live, &live).await.map(|_| ()).map_err(|e| e.error)
        })
    }
    fn snooze_choices(&self, id: &str) -> BoxFut<Result<Vec<Value>, String>> {
        let (s, id) = (self.0.clone(), id.to_owned());
        Box::pin(async move {
            let (choices, _, _) = crate::assistant::card_snooze_service::choices_for(&s, &id).await.map_err(|r| r.error)?;
            Ok(choices.iter().map(|c| c.to_json()).collect())
        })
    }
    fn snooze_card(&self, id: &str, choice: &str, rev: Option<i64>, past_deadline: bool) -> BoxFut<Result<Value, String>> {
        let (s, id, choice) = (self.0.clone(), id.to_owned(), choice.to_owned());
        Box::pin(async move {
            let ask = crate::assistant::card_snooze_service::Ask { choice: Some(choice), until: None, rev, confirm_past_deadline: past_deadline, by: "user", channel: "telegram" };
            crate::assistant::card_snooze_service::snooze_card(&s, &id, ask).await.map_err(|r| r.error)
        })
    }
    fn unsnooze_card(&self, id: &str) -> BoxFut<Result<Value, String>> {
        let (s, id) = (self.0.clone(), id.to_owned());
        Box::pin(async move { crate::assistant::card_snooze_service::unsnooze_card(&s, &id).await.map_err(|r| r.error) })
    }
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
        let fut = self.status_reply();
        Box::pin(async move { fut.await.html })
    }
    fn status_reply(&self) -> BoxFut<StatusReply> {
        let s = self.0.clone();
        Box::pin(async move {
            const STATUS_MAX_ITEMS: usize = 10;
            const STATUS_MAX_CARDS: usize = 5;
            const TITLE_MAX: usize = 60;
            const ERROR_MAX: usize = 120;
            let attention = crate::assistant::hub_tools::call_attention(&s, &json!({"since": "today"}))
                .await
                .unwrap_or_else(|_| json!({}));

            let chat_name = |c: &Value| -> String {
                let raw = c["title"].as_str().map(str::trim).filter(|t| !t.is_empty());
                let fallback = format!(
                    "Session {}",
                    c["sessionId"].as_str().unwrap_or("").chars().take(8).collect::<String>()
                );
                crate::notifications::format::truncate_text(
                    &redact_for_telegram(raw.unwrap_or(&fallback)),
                    TITLE_MAX,
                )
            };
            let first_line = |text: &str| -> String {
                let first = text.split('\n').map(str::trim).find(|l| !l.is_empty()).unwrap_or("an error");
                crate::notifications::format::truncate_text(first, ERROR_MAX)
            };

            struct Line {
                icon: &'static str,
                chat: Value,
                text: String,
                card: Option<Value>,
            }
            let mut lines: Vec<Line> = Vec::new();
            for c in attention["needsDecision"].as_array().into_iter().flatten() {
                let sid = c["sessionId"].as_str().unwrap_or_default();
                let card = s.chats.live_card(sid);
                let queued = c["queuedCards"].as_u64().unwrap_or(0);
                let suffix = if queued > 0 { format!(" (+{queued} more)") } else { String::new() };
                lines.push(Line {
                    icon: "🔐",
                    chat: c.clone(),
                    text: format!("waiting for your decision{suffix}"),
                    card,
                });
            }
            for c in attention["running"].as_array().into_iter().flatten() {
                lines.push(Line { icon: "⏳", chat: c.clone(), text: "running".into(), card: None });
            }
            for c in attention["lostCards"].as_array().into_iter().flatten() {
                let kind = c["kind"].as_str().unwrap_or("approval");
                lines.push(Line {
                    icon: "⚠️",
                    chat: c.clone(),
                    text: format!("its {kind} card was lost when PPM restarted — open it in PPM"),
                    card: None,
                });
            }
            for c in attention["stopped"].as_array().into_iter().flatten() {
                let err = first_line(c["error"].as_str().unwrap_or(""));
                lines.push(Line {
                    icon: "⛔",
                    chat: c.clone(),
                    text: format!("stopped: {err}"),
                    card: None,
                });
            }
            for c in attention["finishedUnread"].as_array().into_iter().flatten() {
                lines.push(Line { icon: "✅", chat: c.clone(), text: "finished, not read yet".into(), card: None });
            }
            for c in attention["finishedRead"].as_array().into_iter().flatten() {
                lines.push(Line { icon: "☑️", chat: c.clone(), text: "finished".into(), card: None });
            }

            let shown_len = lines.len().min(STATUS_MAX_ITEMS);
            let more_obj = attention["more"].as_object();
            let more_cards = more_obj.and_then(|m| m.get("assistantCards")).and_then(Value::as_u64).unwrap_or(0) as usize;
            let more_reports = more_obj.and_then(|m| m.get("unseenReports")).and_then(Value::as_u64).unwrap_or(0) as usize;
            // Only the chat groups: cards, reports and tasks are counted where they are shown.
            let more_chats: usize = more_obj
                .into_iter()
                .flatten()
                .filter(|(k, _)| !matches!(k.as_str(), "assistantCards" | "unseenReports" | "waitingTasks"))
                .map(|(_, v)| v.as_u64().unwrap_or(0) as usize)
                .sum();
            let more = lines.len().saturating_sub(shown_len) + more_chats;

            let kind_text = |kind: &str| match kind {
                "needs_decision" => "needs your decision",
                "urgent" => "urgent",
                "approval" => "waiting for your approval",
                "question" => "waiting for your answer",
                "rules_change" => "a rules change to approve",
                "budget" => "the Assistant paused",
                _ => "waiting for you",
            };
            let open_cards = attention["assistantCards"].as_array().cloned().unwrap_or_default();
            let mut card_lines: Vec<String> = open_cards
                .iter()
                .take(STATUS_MAX_CARDS)
                .map(|c| {
                    let title = crate::notifications::format::truncate_text(
                        &redact_for_telegram(c["title"].as_str().unwrap_or("")),
                        TITLE_MAX,
                    );
                    let project = c["project"]
                        .as_str()
                        .filter(|p| !p.is_empty())
                        .map(|p| format!(" · {}", crate::notifications::escape_html(&redact_for_telegram(p))))
                        .unwrap_or_default();
                    let kind = kind_text(c["kind"].as_str().unwrap_or(""));
                    format!("📌 <b>{}</b>{project} — {kind}", crate::notifications::escape_html(&title))
                })
                .collect();
            let cards_held = more_cards + open_cards.len().saturating_sub(STATUS_MAX_CARDS);
            if cards_held > 0 {
                card_lines.push(format!("<i>{cards_held} more cards in the PPM Assistant.</i>"));
            }
            // The done and failed reports not dismissed yet: after the decisions, as in PPM's "Waiting on you".
            let reports = attention["unseenReports"].as_array().cloned().unwrap_or_default();
            for c in reports.iter().take(STATUS_MAX_CARDS) {
                let title = crate::notifications::format::truncate_text(&redact_for_telegram(c["title"].as_str().unwrap_or("")), TITLE_MAX);
                let project = c["project"]
                    .as_str()
                    .filter(|p| !p.is_empty())
                    .map(|p| format!(" · {}", crate::notifications::escape_html(&redact_for_telegram(p))))
                    .unwrap_or_default();
                let kind = if c["kind"] == "failed" { "a failed report" } else { "a report" };
                card_lines.push(format!("📄 <b>{}</b>{project} — {kind}", crate::notifications::escape_html(&title)));
            }
            let reports_held = more_reports + reports.len().saturating_sub(STATUS_MAX_CARDS);
            if reports_held > 0 {
                card_lines.push(format!("<i>{reports_held} more reports in the PPM Assistant.</i>"));
            }
            let counts = &attention["waitingCounts"];
            let decisions_n = open_cards.len() + more_cards;
            let reports_n = counts["reports"].as_u64().map_or(reports.len() + more_reports, |n| n as usize);
            // Tasks marked as waiting on the user, as `chats_attention` counts them.
            let (tasks_n, uncovered_n) = (counts["tasks"].as_u64().unwrap_or(0), counts["tasksWithoutCard"].as_u64().unwrap_or(0));
            let task_line = (tasks_n > 0).then(|| {
                format!(
                    "📋 {tasks_n} task{} marked as waiting on you{}",
                    if tasks_n == 1 { "" } else { "s" },
                    if uncovered_n > 0 { format!(", {uncovered_n} with no card") } else { String::new() }
                )
            });
            let card_section: Vec<String> = if card_lines.is_empty() && task_line.is_none() {
                vec![]
            } else {
                let head = match crate::assistant::cards::waiting_split_text(decisions_n, reports_n) {
                    Some(split) => format!("<b>Waiting on you in the PPM Assistant</b> · {split}"),
                    None => "<b>Waiting on you in the PPM Assistant</b>".to_owned(),
                };
                let mut v = vec![head, String::new()];
                v.extend(card_lines);
                if let Some(line) = task_line {
                    v.push(line);
                }
                v.push(String::new());
                v
            };

            if shown_len == 0 && card_section.is_empty() {
                return StatusReply {
                    html: "Nothing needs you today: no card is open, and no chat is waiting, running or finished since midnight.".into(),
                    cards: vec![],
                };
            }
            let home = format!("http://localhost:{}/", crate::notifications::port());
            if shown_len == 0 {
                let mut parts = card_section;
                parts.push(format!(
                    "{}: {}",
                    crate::notifications::escape_html(super::followup_format::OPEN_IN_PPM),
                    crate::notifications::escape_html(&home)
                ));
                return StatusReply { html: parts.join("\n").trim().to_owned(), cards: vec![] };
            }

            let shown = &lines[..shown_len];
            let mut rendered = Vec::with_capacity(shown.len());
            for line in shown {
                let name = crate::notifications::escape_html(&chat_name(&line.chat));
                let project = line.chat["project"]
                    .as_str()
                    .filter(|p| !p.is_empty())
                    .map(|p| format!(" · {}", crate::notifications::escape_html(&redact_for_telegram(p))))
                    .unwrap_or_default();
                let text = crate::notifications::escape_html(&redact_for_telegram(&line.text));
                rendered.push(format!("{} <b>{name}</b>{project} — {text}", line.icon));
            }
            let mut parts = card_section;
            parts.push("<b>Your chats today</b>".into());
            parts.push(String::new());
            parts.extend(rendered);
            if more > 0 {
                parts.push(String::new());
                parts.push(format!("<i>{more} more in PPM.</i>"));
            }
            parts.push(String::new());
            parts.push(format!(
                "{}: {}",
                crate::notifications::escape_html(super::followup_format::OPEN_IN_PPM),
                crate::notifications::escape_html(&home)
            ));

            let cards: Vec<Relayed> = shown
                .iter()
                .filter_map(|line| {
                    let card = line.card.as_ref()?.clone();
                    let project = line.chat["project"].as_str().filter(|p| !p.is_empty())?.to_owned();
                    let session_id = line.chat["sessionId"].as_str()?.to_owned();
                    Some(Relayed {
                        target_session_id: session_id,
                        target_project: project,
                        target_provider: Some(line.chat["providerId"].as_str().unwrap_or("claude").to_owned()),
                        target_title: chat_name(&line.chat),
                        card,
                        title_only: None,
                        on_sent: None,
                        on_moved: None,
                        on_retired: None,
                        manager: false,
                        asked_on_phone: true,
                    })
                })
                .collect();
            StatusReply { html: parts.join("\n"), cards }
        })
    }
}
