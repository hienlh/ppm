//! Card posted when the PPM Assistant creates a task from a Telegram message
//! (`assistant-telegram-task-created.ts`).
use super::{
    backend::Backend,
    buttons::Codes,
    card_relay::SystemClock,
    followup_format::{place_link, OPEN_IN_PPM},
    inbound::Action,
    ports::{self, Lifecycle},
    send_queue::{send_message_task, Message, SendQueue, SendTaskOptions},
    task_card::{created_card_html, importance_label, in_rows, urgency_label, CardContext},
    task_common::{edit_card, TaskField, TaskOp, TaskPress, GONE_TOAST},
    task_message::task_words_buttons,
    tasks_deck::{task_facts, today_ymd, user_timezone},
};
use crate::{
    assistant::digest::Clock,
    notifications::format::{encode_component, truncate_text},
    tasks::store::{self, TaskCreatedEvent, TelegramUpdateOutcome},
    Server,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

pub const CREATED_CARDS_PER_TURN: usize = 5;
const MAX_CARDS: usize = 200;
const MAX_SESSIONS: usize = 64;

const URGENCIES: [&str; 4] = ["now", "today", "week", "later"];
const IMPORTANCES: [&str; 3] = ["must", "should", "nice"];
const DUE_CHOICES: [(&str, &str, Option<i64>); 5] = [
    ("0", "Today", Some(0)),
    ("1", "Tomorrow", Some(1)),
    ("3", "In 3 days", Some(3)),
    ("7", "In a week", Some(7)),
    ("none", "No due date", None),
];

/// `YYYY-MM-DD` `days` after `today`.
pub fn add_days(today: &str, days: i64) -> String {
    let Ok(date) = today.parse::<jiff::civil::Date>() else {
        return today.to_owned();
    };
    date.checked_add(jiff::Span::new().days(days))
        .map(|d| d.to_string())
        .unwrap_or_else(|_| today.to_owned())
}

struct CreatedCard {
    id: String,
    chat_id: String,
    message_id: Option<i64>,
    task_id: String,
    created_history_id: i64,
    revision: i64,
    manager_line: Option<String>,
    inline_link: Option<String>,
    link_button: Option<Value>,
    menu: Option<TaskField>,
    undone: bool,
    seq: u64,
}

impl CreatedCard {
    fn group(&self) -> String {
        format!("task-created:{}:{}", self.id, self.seq)
    }
}

#[derive(Clone)]
struct PendingCreated {
    task_id: String,
    history_id: i64,
}

pub type TaskLinkFn = Arc<dyn Fn(&str, &str) -> Option<String> + Send + Sync>;

pub fn default_task_link(project_name: &str, task_id: &str) -> Option<String> {
    if project_name.is_empty() || task_id.is_empty() {
        return None;
    }
    Some(format!(
        "http://localhost:{}/project/{}?openTask={}",
        crate::notifications::port(),
        encode_component(project_name),
        encode_component(task_id)
    ))
}

pub struct TelegramTaskCreated {
    server: Server,
    queue: SendQueue,
    codes: Arc<Codes<Action>>,
    backend: Arc<dyn Backend>,
    clock: Arc<dyn Clock>,
    task_link: TaskLinkFn,
    cards: Mutex<Vec<CreatedCard>>,
    pending: Mutex<HashMap<String, Vec<PendingCreated>>>,
    pending_order: Mutex<Vec<String>>,
    listeners: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl TelegramTaskCreated {
    pub fn new(
        server: Server,
        queue: SendQueue,
        codes: Arc<Codes<Action>>,
        backend: Arc<dyn Backend>,
    ) -> Arc<Self> {
        Self::with_deps(server, queue, codes, backend, Arc::new(SystemClock), Arc::new(default_task_link))
    }

    pub fn with_deps(
        server: Server,
        queue: SendQueue,
        codes: Arc<Codes<Action>>,
        backend: Arc<dyn Backend>,
        clock: Arc<dyn Clock>,
        task_link: TaskLinkFn,
    ) -> Arc<Self> {
        Arc::new(Self {
            server,
            queue,
            codes,
            backend,
            clock,
            task_link,
            cards: Mutex::default(),
            pending: Mutex::default(),
            pending_order: Mutex::default(),
            listeners: Mutex::default(),
        })
    }

    pub fn attach(self: &Arc<Self>) {
        let mut listeners = self.listeners.lock().unwrap();
        if !listeners.is_empty() {
            return;
        }
        let me = self.clone();
        let mut task_rx = store::subscribe_task_created();
        listeners.push(tokio::spawn(async move {
            loop {
                match task_rx.recv().await {
                    Ok(ev) => me.on_task_created(ev),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                }
            }
        }));
        if let Some(p) = ports::get() {
            let me = self.clone();
            let mut life_rx = p.lifecycle.subscribe();
            listeners.push(tokio::spawn(async move {
                loop {
                    match life_rx.recv().await {
                        Ok(Lifecycle::TurnEnded { session_id, turn_still_running, .. }) if !turn_still_running => {
                            me.flush(&session_id);
                        }
                        Ok(Lifecycle::Migrated { old_session_id, new_session_id }) => {
                            me.on_migrated(&old_session_id, &new_session_id);
                        }
                        Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                    }
                }
            }));
        }
    }

    pub fn detach(&self) {
        for handle in self.listeners.lock().unwrap().drain(..) {
            handle.abort();
        }
        self.pending.lock().unwrap().clear();
        self.pending_order.lock().unwrap().clear();
        let cards = std::mem::take(&mut *self.cards.lock().unwrap());
        for c in cards {
            self.codes.drop_group(&c.group());
        }
    }

    pub fn forget_chat(&self, chat_id: &str) {
        let mut cards = self.cards.lock().unwrap();
        let mut i = 0;
        while i < cards.len() {
            if cards[i].chat_id == chat_id {
                let removed = cards.remove(i);
                self.codes.drop_group(&removed.group());
            } else {
                i += 1;
            }
        }
    }

    pub fn on_task_created(&self, ev: TaskCreatedEvent) {
        if ev.actor_kind != "assistant" || ev.via != "telegram" || ev.unattended {
            return;
        }
        let (Some(session_id), Some(history_id)) = (ev.actor_session_id, ev.history_id) else {
            return;
        };
        let key = self.server.chats.assistant_canonical(&session_id);
        let mut pending = self.pending.lock().unwrap();
        let mut order = self.pending_order.lock().unwrap();
        pending
            .entry(key.clone())
            .or_default()
            .push(PendingCreated { task_id: ev.task_id, history_id });
        order.retain(|k| k != &key);
        order.push(key);
        while pending.len() > MAX_SESSIONS {
            if let Some(oldest) = order.first().cloned() {
                order.remove(0);
                pending.remove(&oldest);
            } else {
                break;
            }
        }
    }

    pub fn on_migrated(&self, old_id: &str, new_id: &str) {
        let mut pending = self.pending.lock().unwrap();
        let mut order = self.pending_order.lock().unwrap();
        let Some(list) = pending.remove(old_id) else { return };
        order.retain(|k| k != old_id && k != new_id);
        pending.entry(new_id.to_owned()).or_default().extend(list);
        order.push(new_id.to_owned());
    }

    pub fn flush(self: &Arc<Self>, session_id: &str) {
        let key = self.server.chats.assistant_canonical(session_id);
        let created = {
            let mut pending = self.pending.lock().unwrap();
            let mut order = self.pending_order.lock().unwrap();
            let list = pending.remove(&key).or_else(|| pending.remove(session_id));
            pending.remove(session_id);
            order.retain(|k| k != &key && k != session_id);
            list.unwrap_or_default()
        };
        if created.is_empty() {
            return;
        }
        let chats = self.backend.chats_for(&key);
        if chats.is_empty() {
            return;
        }
        let Ok(db) = store::open_db(&self.server) else { return };
        let now = self.clock.now();
        let zone = user_timezone(&db);
        let today = today_ymd(now, zone.as_deref());
        for item in created.iter().take(CREATED_CARDS_PER_TURN) {
            let Some(task) = store::showable_task(&db, &self.server.chats, &item.task_id, &today) else {
                continue;
            };
            let pkey = task["projectKey"].as_str().unwrap_or_default();
            let pname = store::project_name_for_key(&db, pkey);
            let placed = (self.task_link)(&pname, &item.task_id).map(|u| place_link(&u, OPEN_IN_PPM));
            let inline_link = placed.as_ref().and_then(|p| p.inline.clone());
            let link_button = placed
                .as_ref()
                .and_then(|p| p.button.as_ref())
                .map(|(text, url)| json!({"text": text, "url": url}));
            let manager_line = self.manager_line(&db, pkey, &pname, item.history_id, now);
            let rev = task["revision"].as_i64().unwrap_or(1);
            for chat_id in &chats {
                self.post(
                    &db,
                    CreatedCard {
                        id: uuid::Uuid::new_v4().simple().to_string()[..12].to_owned(),
                        chat_id: chat_id.clone(),
                        message_id: None,
                        task_id: item.task_id.clone(),
                        created_history_id: item.history_id,
                        revision: rev,
                        manager_line: manager_line.clone(),
                        inline_link: inline_link.clone(),
                        link_button: link_button.clone(),
                        menu: None,
                        undone: false,
                        seq: 0,
                    },
                );
            }
        }
        let more = created.len().saturating_sub(CREATED_CARDS_PER_TURN);
        if more > 0 {
            let html = format!(
                "…and {more} more task{} created. Send /tasks to see them.",
                if more == 1 { "" } else { "s" }
            );
            for chat_id in &chats {
                self.queue.enqueue(
                    chat_id,
                    send_message_task(
                        &self.queue,
                        chat_id,
                        Message { html: html.clone(), markup: None, fallback_html: None, reply_to: None },
                        SendTaskOptions::new("created tasks"),
                    ),
                );
            }
        }
    }

    fn manager_line(
        &self,
        db: &rusqlite::Connection,
        project_key: &str,
        project_name: &str,
        history_id: i64,
        now: i64,
    ) -> Option<String> {
        store::manager_chat(db, project_key)?;
        let waiting = store::pending_news_contains(db, project_key, history_id, now);
        Some(if waiting {
            format!("The {project_name} manager will see it on its next turn.")
        } else {
            format!("The {project_name} manager chat was told.")
        })
    }

    fn post(self: &Arc<Self>, db: &rusqlite::Connection, mut card: CreatedCard) {
        let chat_id = card.chat_id.clone();
        let card_id = card.id.clone();
        let (html, rows) = {
            let mut cards = self.cards.lock().unwrap();
            while cards.len() >= MAX_CARDS {
                let old = cards.remove(0);
                self.codes.drop_group(&old.group());
            }
            let drawn = self.draw_card_locked(db, &mut card, None);
            cards.push(card);
            drawn
        };
        let markup = (!rows.is_empty()).then(|| json!({"inline_keyboard": rows}));
        let mut opts = SendTaskOptions::new("created task card");
        let (me_s, cid_s) = (self.clone(), card_id.clone());
        opts.on_sent = Some(Arc::new(move |message_id, _| {
            if let Some(c) = me_s.cards.lock().unwrap().iter_mut().find(|c| c.id == cid_s) {
                c.message_id = Some(message_id);
            }
        }));
        let (me_d, cid_d) = (self.clone(), card_id);
        opts.on_dropped = Some(Arc::new(move |_| {
            let mut cards = me_d.cards.lock().unwrap();
            if let Some(pos) = cards.iter().position(|c| c.id == cid_d) {
                let old = cards.remove(pos);
                me_d.codes.drop_group(&old.group());
            }
        }));
        self.queue.enqueue(
            &chat_id,
            send_message_task(
                &self.queue,
                &chat_id,
                Message { html, markup, fallback_html: None, reply_to: None },
                opts,
            ),
        );
    }

    pub fn task_at(&self, chat_id: &str, message_id: i64) -> Option<String> {
        self.cards
            .lock()
            .unwrap()
            .iter()
            .find(|c| c.chat_id == chat_id && c.message_id == Some(message_id) && !c.undone)
            .map(|c| c.task_id.clone())
    }

    pub fn owns(&self, ref_id: &str) -> bool {
        self.cards.lock().unwrap().iter().any(|c| c.id == ref_id)
    }

    pub fn press(&self, chat_id: &str, press: &TaskPress, group: &str) -> String {
        {
            let cards = self.cards.lock().unwrap();
            let Some(card) = cards.iter().find(|c| c.id == press.ref_id && c.chat_id == chat_id) else {
                drop(cards);
                self.codes.drop_group(group);
                return GONE_TOAST.into();
            };
            if group != card.group() {
                return "This button is no longer valid.".into();
            }
        }
        self.codes.drop_group(group);
        match press.op {
            TaskOp::Menu => {
                let Some(field) = press.field else {
                    self.redraw(&press.ref_id, chat_id, None);
                    return "This button is no longer valid.".into();
                };
                if let Some(c) = self.cards.lock().unwrap().iter_mut().find(|c| c.id == press.ref_id && c.chat_id == chat_id) {
                    c.menu = Some(field);
                }
                self.redraw(&press.ref_id, chat_id, None);
                if field == TaskField::Due {
                    "Pick a due date".into()
                } else {
                    format!("Pick the {}", field.as_str())
                }
            }
            TaskOp::Back => {
                if let Some(c) = self.cards.lock().unwrap().iter_mut().find(|c| c.id == press.ref_id && c.chat_id == chat_id) {
                    c.menu = None;
                }
                self.redraw(&press.ref_id, chat_id, None);
                "Back".into()
            }
            TaskOp::Set => {
                let (Some(field), Some(value)) = (press.field, press.value.as_deref()) else {
                    self.redraw(&press.ref_id, chat_id, None);
                    return "This button is no longer valid.".into();
                };
                self.set_field(&press.ref_id, chat_id, field, value)
            }
            TaskOp::UndoCreated => self.undo_created(&press.ref_id, chat_id),
            _ => {
                self.redraw(&press.ref_id, chat_id, None);
                "This button is no longer valid.".into()
            }
        }
    }

    fn set_field(&self, card_id: &str, chat_id: &str, field: TaskField, value: &str) -> String {
        let Ok(db) = store::open_db(&self.server) else {
            self.redraw(card_id, chat_id, None);
            return "Something went wrong; see PPM's log.".into();
        };
        let now = self.clock.now();
        let zone = user_timezone(&db);
        let today = today_ymd(now, zone.as_deref());
        let (patch, toast) = match field {
            TaskField::Urgency if URGENCIES.contains(&value) => {
                (json!({"urgency": value}), format!("Urgency: {}", urgency_label(value)))
            }
            TaskField::Importance if IMPORTANCES.contains(&value) => {
                (json!({"importance": value}), format!("Importance: {}", importance_label(value)))
            }
            TaskField::Due => {
                let Some((_, _, days)) = DUE_CHOICES.iter().find(|(v, _, _)| *v == value) else {
                    self.redraw(card_id, chat_id, None);
                    return "This button is no longer valid.".into();
                };
                match days {
                    None => (json!({"dueDate": null}), "No due date".into()),
                    Some(d) => {
                        let due = add_days(&today, *d);
                        (json!({"dueDate": due}), format!("Due {due}"))
                    }
                }
            }
            _ => {
                self.redraw(card_id, chat_id, None);
                return "This button is no longer valid.".into();
            }
        };
        let (task_id, rev) = {
            let mut cards = self.cards.lock().unwrap();
            let Some(c) = cards.iter_mut().find(|c| c.id == card_id && c.chat_id == chat_id) else {
                return GONE_TOAST.into();
            };
            c.menu = None;
            (c.task_id.clone(), c.revision)
        };
        match store::update_from_telegram(&self.server, &task_id, &patch, rev, None, &today, now) {
            TelegramUpdateOutcome::Updated { task, .. } => {
                if let Some(c) = self.cards.lock().unwrap().iter_mut().find(|c| c.id == card_id && c.chat_id == chat_id) {
                    c.revision = task["revision"].as_i64().unwrap_or(rev + 1);
                }
                self.redraw(card_id, chat_id, None);
                toast
            }
            TelegramUpdateOutcome::Stale { current_revision } => {
                if let Some(c) = self.cards.lock().unwrap().iter_mut().find(|c| c.id == card_id && c.chat_id == chat_id) {
                    c.revision = current_revision;
                }
                self.redraw(card_id, chat_id, Some("Changed elsewhere — here is the current state."));
                "Changed elsewhere".into()
            }
            TelegramUpdateOutcome::Gone => {
                self.redraw(card_id, chat_id, None);
                "This task is no longer there.".into()
            }
            TelegramUpdateOutcome::Error(msg) => {
                self.redraw(card_id, chat_id, None);
                truncate_text(&msg, 150)
            }
        }
    }

    fn undo_created(&self, card_id: &str, chat_id: &str) -> String {
        let Ok(db) = store::open_db(&self.server) else {
            self.redraw(card_id, chat_id, None);
            return "Could not undo; see PPM's log.".into();
        };
        let now = self.clock.now();
        let zone = user_timezone(&db);
        let today = today_ymd(now, zone.as_deref());
        let (task_id, card_rev, created_history_id) = {
            let cards = self.cards.lock().unwrap();
            let Some(c) = cards.iter().find(|c| c.id == card_id && c.chat_id == chat_id) else {
                return GONE_TOAST.into();
            };
            (c.task_id.clone(), c.revision, c.created_history_id)
        };
        let task = store::showable_task(&db, &self.server.chats, &task_id, &today);
        let Some(task) = task else {
            if let Some(c) = self.cards.lock().unwrap().iter_mut().find(|c| c.id == card_id && c.chat_id == chat_id) {
                c.undone = true;
            }
            self.redraw(card_id, chat_id, None);
            return "Already removed.".into();
        };
        let current_rev = task["revision"].as_i64().unwrap_or(0);
        if current_rev != card_rev {
            if let Some(c) = self.cards.lock().unwrap().iter_mut().find(|c| c.id == card_id && c.chat_id == chat_id) {
                c.revision = current_rev;
            }
            self.redraw(card_id, chat_id, Some("Changed elsewhere — here is the current state."));
            return "Changed elsewhere — not undone.".into();
        }
        let result = if current_rev == 1 {
            store::undo_from_telegram(&self.server, created_history_id, now).map(|_| ())
        } else {
            match store::soft_delete_from_telegram(&self.server, &task_id, card_rev, Some("Undo from Telegram"), &today, now) {
                TelegramUpdateOutcome::Updated { .. } => Ok(()),
                TelegramUpdateOutcome::Stale { .. } => Err("Changed elsewhere — not undone.".into()),
                TelegramUpdateOutcome::Gone => Err("Already removed.".into()),
                TelegramUpdateOutcome::Error(e) => Err(e),
            }
        };
        match result {
            Ok(()) => {
                if let Some(c) = self.cards.lock().unwrap().iter_mut().find(|c| c.id == card_id && c.chat_id == chat_id) {
                    c.undone = true;
                }
                self.redraw(card_id, chat_id, None);
                "Undone".into()
            }
            Err(e) => {
                self.redraw(card_id, chat_id, None);
                truncate_text(&e, 150)
            }
        }
    }

    fn redraw(&self, card_id: &str, chat_id: &str, note: Option<&str>) {
        let Ok(db) = store::open_db(&self.server) else { return };
        let edit = {
            let mut cards = self.cards.lock().unwrap();
            let Some(card) = cards.iter_mut().find(|c| c.id == card_id && c.chat_id == chat_id) else {
                return;
            };
            let Some(mid) = card.message_id else { return };
            let (html, rows) = self.draw_card_locked(&db, card, note);
            Some((mid, html, rows))
        };
        if let Some((mid, html, rows)) = edit {
            edit_card(&self.queue, chat_id, mid, html, rows);
        }
    }

    fn draw_card_locked(
        &self,
        db: &rusqlite::Connection,
        card: &mut CreatedCard,
        note: Option<&str>,
    ) -> (String, Vec<Value>) {
        self.codes.drop_group(&card.group());
        card.seq += 1;
        let group = card.group();
        let chat = card.chat_id.clone();
        let codes = &self.codes;
        let key = |text: &str, press: TaskPress| -> Value {
            json!({
                "text": text,
                "callback_data": codes.mint(&chat, &group, Action::Task(press)),
            })
        };
        let now = self.clock.now();
        let zone = user_timezone(db);
        let today = today_ymd(now, zone.as_deref());
        let task = crate::tasks::list::related_at(db, &self.server.chats, Some(&card.task_id), None, true, &today)
            .ok()
            .and_then(|mut v| v.pop());
        let Some(task) = task else {
            return ("<i>This task is no longer there.</i>".into(), Vec::new());
        };
        card.revision = task["revision"].as_i64().unwrap_or(card.revision);
        let pkey = task["projectKey"].as_str().unwrap_or_default();
        let ctx = CardContext { detail: store::task_detail(db, pkey), today: &today, now };
        let mut html = created_card_html(
            &task_facts(db, &self.server.chats, &task),
            ctx,
            card.manager_line.as_deref(),
            note,
            card.undone,
        );
        if card.undone || !task["deletedAt"].is_null() {
            return (html, Vec::new());
        }
        if let Some(inline) = &card.inline_link {
            html.push_str(&format!("\n\n{inline}"));
        }
        let cid = card.id.clone();
        if let Some(menu) = card.menu {
            let current_urgency = task["urgency"].as_str().unwrap_or("later");
            let current_importance = task["importance"].as_str().unwrap_or("should");
            let current_due = task["dueDate"].as_str();
            let choices: Vec<(String, String, bool)> = match menu {
                TaskField::Urgency => URGENCIES
                    .iter()
                    .map(|&u| (u.to_owned(), urgency_label(u).to_owned(), current_urgency == u))
                    .collect(),
                TaskField::Importance => IMPORTANCES
                    .iter()
                    .map(|&i| (i.to_owned(), importance_label(i).to_owned(), current_importance == i))
                    .collect(),
                TaskField::Due => DUE_CHOICES
                    .iter()
                    .map(|&(val, label, days)| {
                        let on = match days {
                            None => current_due.is_none(),
                            Some(d) => current_due == Some(add_days(&today, d).as_str()),
                        };
                        (val.to_owned(), label.to_owned(), on)
                    })
                    .collect(),
            };
            let buttons: Vec<Value> = choices
                .into_iter()
                .map(|(val, label, on)| {
                    let mut p = TaskPress::op(&cid, TaskOp::Set);
                    p.field = Some(menu);
                    p.value = Some(val);
                    key(&if on { format!("● {label}") } else { label }, p)
                })
                .collect();
            let mut rows: Vec<Value> = in_rows(&buttons, 3).into_iter().map(Value::Array).collect();
            rows.push(Value::Array(vec![key("‹ Back", TaskPress::op(&cid, TaskOp::Back))]));
            return (html, rows);
        }
        let mut menu_row = Vec::new();
        for (label, field) in [
            ("Urgency", TaskField::Urgency),
            ("Importance", TaskField::Importance),
            ("Due", TaskField::Due),
        ] {
            let mut p = TaskPress::op(&cid, TaskOp::Menu);
            p.field = Some(field);
            menu_row.push(key(label, p));
        }
        let mut second_row = vec![key("↶ Undo", TaskPress::op(&cid, TaskOp::UndoCreated))];
        if let Some(btn) = &card.link_button {
            second_row.push(btn.clone());
        }
        let third_row = task_words_buttons(db, &cid, &key, &task);
        let rows = vec![Value::Array(menu_row), Value::Array(second_row), Value::Array(third_row)];
        (html, rows)
    }
}
