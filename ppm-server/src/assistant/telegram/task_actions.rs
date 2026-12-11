//! `/tasks` on Telegram: one task per card, changed in place by buttons, with no AI turn
//! (`assistant-telegram-task-actions.ts`).
use super::{
    buttons::Codes,
    card_relay::SystemClock,
    inbound::Action,
    send_queue::{send_message_task, Message, SendQueue, SendTaskOptions},
    task_card::StatusChange,
    task_common::{button_text, edit_card, TaskOp, TaskPress, GONE_TOAST},
    tasks_deck::{
        clock_time, find_task_project, open_children_lines, today_ymd, user_timezone, DeckStore, DeckView, ResultView,
        StatusUndo, DECK_MAX_TASKS,
    },
    tasks_deck_draw::{card_at, draw_deck},
};
use crate::{
    assistant::digest::Clock,
    notifications::format::{escape_html, truncate_text},
    tasks::{
        store::{self, TelegramUpdateOutcome},
        wake::{self, Outcome as WakeOutcome},
    },
    Server,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

/// How long a status change's result stays before moving to the next task, when nothing is asked.
pub const AUTO_ADVANCE_MS: i64 = 2000;

pub struct TelegramTasks {
    server: Server,
    queue: SendQueue,
    codes: Arc<Codes<Action>>,
    clock: Arc<dyn Clock>,
    decks: Mutex<DeckStore>,
}

impl TelegramTasks {
    pub fn new(server: Server, queue: SendQueue, codes: Arc<Codes<Action>>) -> Arc<Self> {
        Self::with_clock(server, queue, codes, Arc::new(SystemClock))
    }

    pub fn with_clock(
        server: Server,
        queue: SendQueue,
        codes: Arc<Codes<Action>>,
        clock: Arc<dyn Clock>,
    ) -> Arc<Self> {
        Arc::new(Self {
            server,
            queue,
            codes,
            clock,
            decks: Mutex::default(),
        })
    }

    /// `/tasks [project]`: deals a new deck as a new message, or explains why none can be dealt.
    pub fn show_deck(self: &Arc<Self>, chat_id: &str, args: &str, reply: &dyn Fn(String)) {
        let Ok(db) = store::open_db(&self.server) else {
            reply("⚠️ Something went wrong; see PPM's log.".into());
            return;
        };
        let projects = store::enabled_projects(&db);
        if projects.is_empty() {
            reply("No project has Tasks switched on. Turn them on in PPM (the project's Tasks settings).".into());
            return;
        }
        let mut project_key: Option<String> = None;
        if !args.trim().is_empty() {
            let Some(found) = find_task_project(args, &projects) else {
                let names = projects
                    .iter()
                    .map(|p| format!("<code>{}</code>", escape_html(&p.name)))
                    .collect::<Vec<_>>()
                    .join(", ");
                reply(format!(
                    "No project called \"{}\" has Tasks on. Try: {names}.",
                    escape_html(&truncate_text(args.trim(), 60))
                ));
                return;
            };
            project_key = Some(found.project_key.clone());
        }
        // One deck per chat: drop any earlier deck's buttons and timers first.
        self.forget_chat(chat_id);
        let now = self.clock.now();
        let zone = user_timezone(&db);
        let today = today_ymd(now, zone.as_deref());
        let task_ids = store::list_open_ids(&db, project_key.as_deref(), &today, DECK_MAX_TASKS);
        let codes = &self.codes;
        let deck_id = self
            .decks
            .lock()
            .unwrap()
            .create(chat_id, project_key, task_ids, |old| codes.drop_group(&old.group()));
        let (html, rows) = {
            let mut decks = self.decks.lock().unwrap();
            let Some(deck) = decks.get_mut(&deck_id, chat_id) else { return };
            self.draw_locked(&db, deck)
        };
        let markup = (!rows.is_empty()).then(|| json!({"inline_keyboard": rows}));
        let mut opts = SendTaskOptions::new("tasks deck");
        let (me_sent, deck_sent, chat_sent) = (self.clone(), deck_id.clone(), chat_id.to_owned());
        opts.on_sent = Some(Arc::new(move |message_id, _| {
            if let Some(d) = me_sent.decks.lock().unwrap().get_mut(&deck_sent, &chat_sent) {
                d.message_id = Some(message_id);
            }
        }));
        let (me_drop, deck_drop) = (self.clone(), deck_id);
        opts.on_dropped = Some(Arc::new(move |_| {
            me_drop.drop_deck(&deck_drop);
        }));
        self.queue.enqueue(
            chat_id,
            send_message_task(
                &self.queue,
                chat_id,
                Message { html, markup, fallback_html: None, reply_to: None },
                opts,
            ),
        );
    }

    /// The task a `/tasks` message of this chat shows now; `None` when empty or not a deck.
    pub fn task_at(&self, chat_id: &str, message_id: i64) -> Option<String> {
        self.decks.lock().unwrap().task_at(chat_id, message_id)
    }

    pub fn forget_chat(&self, chat_id: &str) {
        let dropped = self.decks.lock().unwrap().drop_chat(chat_id);
        for deck in dropped {
            self.codes.drop_group(&deck.group());
        }
    }

    pub fn stop(&self) {
        let dropped = self.decks.lock().unwrap().clear();
        for deck in dropped {
            self.codes.drop_group(&deck.group());
        }
    }

    fn drop_deck(&self, id: &str) {
        if let Some(deck) = self.decks.lock().unwrap().drop_id(id) {
            self.codes.drop_group(&deck.group());
        }
    }

    /// Handles a deck button press; returns the toast to show.
    pub async fn press(self: &Arc<Self>, chat_id: &str, press: &TaskPress, group: &str) -> String {
        {
            let decks = self.decks.lock().unwrap();
            let Some(deck) = decks.get(&press.ref_id, chat_id) else {
                drop(decks);
                self.codes.drop_group(group);
                return GONE_TOAST.into();
            };
            if press.op == TaskOp::Position {
                return format!("Task {} of {}", deck.index + 1, deck.task_ids.len());
            }
            if group != deck.group() {
                return "This button is no longer valid.".into();
            }
        }
        self.codes.drop_group(group);
        match press.op {
            TaskOp::Status => {
                let (Some(task_id), Some(status_id)) = (press.task_id.as_deref(), press.status_id.as_deref()) else {
                    self.redraw(&press.ref_id, chat_id);
                    return "This button is no longer valid.".into();
                };
                self.change_status(&press.ref_id, chat_id, task_id, status_id)
            }
            TaskOp::Tell => self.tell(&press.ref_id, chat_id, true).await,
            TaskOp::Later => self.tell(&press.ref_id, chat_id, false).await,
            TaskOp::Undo => self.undo(&press.ref_id, chat_id),
            TaskOp::Next => {
                self.advance(&press.ref_id, chat_id);
                "Next task".into()
            }
            TaskOp::Prev | TaskOp::NextPage => self.page(&press.ref_id, chat_id, press.op == TaskOp::Prev),
            TaskOp::Filter => self.filter(&press.ref_id, chat_id, press.project_key.clone()),
            TaskOp::Children => self.show_children(&press.ref_id, chat_id),
            TaskOp::Back => self.back(&press.ref_id, chat_id),
            _ => {
                self.redraw(&press.ref_id, chat_id);
                "This button is no longer valid.".into()
            }
        }
    }

    fn page(self: &Arc<Self>, deck_id: &str, chat_id: &str, prev: bool) -> String {
        let Ok(db) = store::open_db(&self.server) else {
            return "Something went wrong; see PPM's log.".into();
        };
        let now = self.clock.now();
        let zone = user_timezone(&db);
        let today = today_ymd(now, zone.as_deref());
        let (toast, edit) = {
            let mut decks = self.decks.lock().unwrap();
            let Some(deck) = decks.get_mut(deck_id, chat_id) else {
                return GONE_TOAST.into();
            };
            deck.cancel_timer();
            let n = deck.task_ids.len();
            if n > 0 {
                deck.index = (deck.index + if prev { n - 1 } else { 1 }) % n;
            }
            deck.view = card_at(&db, &self.server.chats, deck, &today, None);
            let idx = (deck.index + 1).min(n);
            let edit = self.prepare_edit_locked(&db, deck);
            (format!("Task {idx} of {n}"), edit)
        };
        if let Some((mid, html, rows)) = edit {
            edit_card(&self.queue, chat_id, mid, html, rows);
        }
        toast
    }

    fn filter(self: &Arc<Self>, deck_id: &str, chat_id: &str, project_key: Option<String>) -> String {
        let Ok(db) = store::open_db(&self.server) else {
            return "Something went wrong; see PPM's log.".into();
        };
        let now = self.clock.now();
        let zone = user_timezone(&db);
        let today = today_ymd(now, zone.as_deref());
        let task_ids = store::list_open_ids(&db, project_key.as_deref(), &today, DECK_MAX_TASKS);
        let toast = match project_key.as_deref() {
            Some(k) => store::project_name_for_key(&db, k),
            None => "All projects".into(),
        };
        let edit = {
            let mut decks = self.decks.lock().unwrap();
            let Some(deck) = decks.get_mut(deck_id, chat_id) else {
                return GONE_TOAST.into();
            };
            deck.cancel_timer();
            deck.project_key = project_key;
            deck.task_ids = task_ids;
            deck.index = 0;
            deck.view = card_at(&db, &self.server.chats, deck, &today, None);
            self.prepare_edit_locked(&db, deck)
        };
        if let Some((mid, html, rows)) = edit {
            edit_card(&self.queue, chat_id, mid, html, rows);
        }
        toast
    }

    fn show_children(self: &Arc<Self>, deck_id: &str, chat_id: &str) -> String {
        let Ok(db) = store::open_db(&self.server) else {
            return "Something went wrong; see PPM's log.".into();
        };
        let (toast, edit) = {
            let mut decks = self.decks.lock().unwrap();
            let Some(deck) = decks.get_mut(deck_id, chat_id) else {
                return GONE_TOAST.into();
            };
            match deck.view.clone() {
                DeckView::Result(res) => {
                    deck.cancel_timer();
                    deck.view = DeckView::Children { task_id: res.task_id.clone(), back: res };
                    let edit = self.prepare_edit_locked(&db, deck);
                    ("Open child tasks".to_owned(), edit)
                }
                _ => {
                    let edit = self.prepare_edit_locked(&db, deck);
                    ("This button is no longer valid.".to_owned(), edit)
                }
            }
        };
        if let Some((mid, html, rows)) = edit {
            edit_card(&self.queue, chat_id, mid, html, rows);
        }
        toast
    }

    fn back(self: &Arc<Self>, deck_id: &str, chat_id: &str) -> String {
        let Ok(db) = store::open_db(&self.server) else {
            return "Something went wrong; see PPM's log.".into();
        };
        let (schedule, edit) = {
            let mut decks = self.decks.lock().unwrap();
            let Some(deck) = decks.get_mut(deck_id, chat_id) else {
                return GONE_TOAST.into();
            };
            if let DeckView::Children { back, .. } = deck.view.clone() {
                deck.view = DeckView::Result(back);
            }
            let schedule = matches!(&deck.view, DeckView::Result(r) if !r.ask_tell);
            let edit = self.prepare_edit_locked(&db, deck);
            (schedule, edit)
        };
        if let Some((mid, html, rows)) = edit {
            edit_card(&self.queue, chat_id, mid, html, rows);
        }
        if schedule {
            self.schedule_advance(deck_id, chat_id);
        }
        "Back".into()
    }

    fn change_status(self: &Arc<Self>, deck_id: &str, chat_id: &str, task_id: &str, status_id: &str) -> String {
        let expected_rev = {
            let decks = self.decks.lock().unwrap();
            let Some(deck) = decks.get(deck_id, chat_id) else {
                return GONE_TOAST.into();
            };
            match &deck.view {
                DeckView::Card { task_id: tid, revision, .. } if tid == task_id => *revision,
                _ => {
                    drop(decks);
                    self.redraw(deck_id, chat_id);
                    return "This button is no longer valid.".into();
                }
            }
        };
        let Ok(db) = store::open_db(&self.server) else {
            self.redraw(deck_id, chat_id);
            return "Something went wrong; see PPM's log.".into();
        };
        let now = self.clock.now();
        let zone = user_timezone(&db);
        let today = today_ymd(now, zone.as_deref());
        let Some(before) = store::showable_task(&db, &self.server.chats, task_id, &today) else {
            self.show_card(deck_id, chat_id, None);
            return "This task is no longer there.".into();
        };
        let outcome = store::update_from_telegram(
            &self.server,
            task_id,
            &json!({"statusId": status_id}),
            expected_rev,
            None,
            &today,
            now,
        );
        let updated = match outcome {
            TelegramUpdateOutcome::Updated { task, .. } => task,
            TelegramUpdateOutcome::Stale { .. } => {
                self.show_card(deck_id, chat_id, Some("Changed elsewhere — here is the current state.".into()));
                return "Changed elsewhere".into();
            }
            TelegramUpdateOutcome::Gone => {
                self.show_card(deck_id, chat_id, None);
                return "This task is no longer there.".into();
            }
            TelegramUpdateOutcome::Error(msg) => {
                self.show_card(deck_id, chat_id, None);
                return truncate_text(&msg, 150);
            }
        };

        let pkey = before["projectKey"].as_str().unwrap_or_default();
        let statuses = store::list_statuses(&db, pkey);
        let status_name = |sid: &str| {
            statuses
                .iter()
                .find(|s| s.id == sid)
                .map(|s| s.name.clone())
                .unwrap_or_else(|| "Unknown status".into())
        };
        let from_id = before["statusId"].as_str().unwrap_or_default().to_owned();
        let from_name = status_name(&from_id);
        let to_name = status_name(status_id);
        let has_manager = store::manager_chat(&db, pkey).is_some();
        let open_children = open_children_lines(&db, &self.server.chats, task_id, &today).len();
        let at = clock_time(now, zone.as_deref());
        let rev_after = updated["revision"].as_i64().unwrap_or(expected_rev + 1);

        let (ask_tell, edit) = {
            let mut decks = self.decks.lock().unwrap();
            let Some(deck) = decks.get_mut(deck_id, chat_id) else {
                return GONE_TOAST.into();
            };
            deck.undo = Some(StatusUndo {
                task_id: task_id.to_owned(),
                title: before["title"].as_str().unwrap_or_default().to_owned(),
                from_status_id: from_id,
                revision_after: rev_after,
            });
            let ask_tell = has_manager && !deck.asked.contains(task_id);
            if ask_tell {
                deck.asked.insert(task_id.to_owned());
            }
            deck.view = DeckView::Result(ResultView {
                task_id: task_id.to_owned(),
                ask_tell,
                change: StatusChange {
                    from: from_name,
                    to: to_name.clone(),
                    at,
                    open_children,
                    manager_line: None,
                },
            });
            (ask_tell, self.prepare_edit_locked(&db, deck))
        };
        if let Some((mid, html, rows)) = edit {
            edit_card(&self.queue, chat_id, mid, html, rows);
        }
        if !ask_tell {
            self.schedule_advance(deck_id, chat_id);
        }
        format!("Marked {}", button_text(&to_name, 60))
    }

    async fn tell(self: &Arc<Self>, deck_id: &str, chat_id: &str, wake_now: bool) -> String {
        let view = {
            let decks = self.decks.lock().unwrap();
            let Some(deck) = decks.get(deck_id, chat_id) else {
                return GONE_TOAST.into();
            };
            match &deck.view {
                DeckView::Result(r) if r.ask_tell => r.clone(),
                _ => {
                    drop(decks);
                    self.redraw(deck_id, chat_id);
                    return "This button is no longer valid.".into();
                }
            }
        };
        let (project_key, project_name) = match store::open_db(&self.server) {
            Ok(db) => {
                let now = self.clock.now();
                let zone = user_timezone(&db);
                let today = today_ymd(now, zone.as_deref());
                match store::showable_task(&db, &self.server.chats, &view.task_id, &today) {
                    Some(t) => {
                        let pk = t["projectKey"].as_str().unwrap_or_default().to_owned();
                        let pn = store::project_name_for_key(&db, &pk);
                        (Some(pk), pn)
                    }
                    None => (None, "project".into()),
                }
            }
            Err(_) => (None, "project".into()),
        };
        let mut toast = format!("The {project_name} manager will see it on its next turn");
        if wake_now {
            if let Some(pk) = project_key {
                match wake::wake_manager(self.server.clone(), pk).await {
                    Ok(WakeOutcome::Sent(_)) => {
                        toast = format!("Sent to the {project_name} manager");
                    }
                    Ok(WakeOutcome::Nothing) => {}
                    Ok(WakeOutcome::NoSession) => {
                        log_info!("telegram", "/tasks: the {project_name} manager was not woken (no_manager)");
                    }
                    Ok(WakeOutcome::Budget(err)) => {
                        log_info!("telegram", "/tasks: the {project_name} manager was not woken (budget: {err})");
                    }
                    Ok(WakeOutcome::Error(err)) => {
                        log_info!("telegram", "/tasks: the {project_name} manager was not woken (error: {err})");
                    }
                    Err(e) => {
                        log_info!("telegram", "/tasks: the {project_name} manager was not woken ({})", e.1);
                    }
                }
            }
        }
        let edit_and_schedule = if let Ok(db) = store::open_db(&self.server) {
            let mut decks = self.decks.lock().unwrap();
            if let Some(deck) = decks.get_mut(deck_id, chat_id) {
                if deck.view == DeckView::Result(view.clone()) {
                    let mut next_view = view;
                    next_view.ask_tell = false;
                    next_view.change.manager_line = Some(format!("{toast}."));
                    deck.view = DeckView::Result(next_view);
                    Some(self.prepare_edit_locked(&db, deck))
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        if let Some(edit) = edit_and_schedule {
            if let Some((mid, html, rows)) = edit {
                edit_card(&self.queue, chat_id, mid, html, rows);
            }
            self.schedule_advance(deck_id, chat_id);
        }
        toast
    }

    fn undo(self: &Arc<Self>, deck_id: &str, chat_id: &str) -> String {
        let undo = {
            let mut decks = self.decks.lock().unwrap();
            let Some(deck) = decks.get_mut(deck_id, chat_id) else {
                return GONE_TOAST.into();
            };
            deck.cancel_timer();
            deck.undo.take()
        };
        let Some(undo) = undo else {
            self.redraw(deck_id, chat_id);
            return "Nothing to undo.".into();
        };
        let Ok(db) = store::open_db(&self.server) else {
            self.redraw(deck_id, chat_id);
            return "Something went wrong; see PPM's log.".into();
        };
        let now = self.clock.now();
        let zone = user_timezone(&db);
        let today = today_ymd(now, zone.as_deref());
        let current = store::showable_task(&db, &self.server.chats, &undo.task_id, &today);
        if current.as_ref().and_then(|t| t["revision"].as_i64()) != Some(undo.revision_after) {
            self.redraw(deck_id, chat_id);
            return "Changed since — not undone.".into();
        }
        match store::update_from_telegram(
            &self.server,
            &undo.task_id,
            &json!({"statusId": undo.from_status_id}),
            undo.revision_after,
            Some("Undo from Telegram"),
            &today,
            now,
        ) {
            TelegramUpdateOutcome::Updated { .. } => {}
            TelegramUpdateOutcome::Stale { .. } | TelegramUpdateOutcome::Gone => {
                self.redraw(deck_id, chat_id);
                return "Changed since — not undone.".into();
            }
            TelegramUpdateOutcome::Error(msg) => {
                self.redraw(deck_id, chat_id);
                return truncate_text(&msg, 150);
            }
        }
        let edit = {
            let mut decks = self.decks.lock().unwrap();
            let Some(deck) = decks.get_mut(deck_id, chat_id) else {
                return "Undone".into();
            };
            if let Some(at) = deck.task_ids.iter().position(|id| id == &undo.task_id) {
                deck.index = at;
            } else {
                let pos = deck.index.min(deck.task_ids.len());
                deck.task_ids.insert(pos, undo.task_id);
                deck.index = pos;
            }
            deck.view = card_at(&db, &self.server.chats, deck, &today, None);
            self.prepare_edit_locked(&db, deck)
        };
        if let Some((mid, html, rows)) = edit {
            edit_card(&self.queue, chat_id, mid, html, rows);
        }
        "Undone".into()
    }

    fn schedule_advance(self: &Arc<Self>, deck_id: &str, chat_id: &str) {
        let expected_view = {
            let mut decks = self.decks.lock().unwrap();
            let Some(deck) = decks.get_mut(deck_id, chat_id) else { return };
            deck.cancel_timer();
            deck.view.clone()
        };
        let (me, did, cid, expected_for_timer) =
            (self.clone(), deck_id.to_owned(), chat_id.to_owned(), expected_view.clone());
        let cancel = self.clock.set_timer(
            Box::new(move || {
                let matches = {
                    let mut decks = me.decks.lock().unwrap();
                    match decks.get_mut(&did, &cid) {
                        Some(deck) if deck.view == expected_for_timer => {
                            deck.cancel_advance = None;
                            true
                        }
                        _ => false,
                    }
                };
                if matches {
                    me.advance(&did, &cid);
                }
            }),
            AUTO_ADVANCE_MS,
        );
        if let Some(deck) = self.decks.lock().unwrap().get_mut(deck_id, chat_id) {
            if deck.view == expected_view {
                deck.cancel_advance = Some(cancel);
            } else {
                cancel();
            }
        } else {
            cancel();
        }
    }

    fn advance(&self, deck_id: &str, chat_id: &str) {
        let Ok(db) = store::open_db(&self.server) else { return };
        let now = self.clock.now();
        let zone = user_timezone(&db);
        let today = today_ymd(now, zone.as_deref());
        let edit = {
            let mut decks = self.decks.lock().unwrap();
            let Some(deck) = decks.get_mut(deck_id, chat_id) else { return };
            deck.cancel_timer();
            let mut found = None;
            for i in (deck.index + 1)..deck.task_ids.len() {
                if let Some(t) = store::showable_task(&db, &self.server.chats, &deck.task_ids[i], &today) {
                    if t["baseGroup"] != "closed" {
                        found = Some(i);
                        break;
                    }
                }
            }
            if let Some(next_i) = found {
                deck.index = next_i;
                deck.view = card_at(&db, &self.server.chats, deck, &today, None);
            } else {
                deck.index = deck.task_ids.len();
                deck.view = DeckView::Empty { finished: true };
            }
            self.prepare_edit_locked(&db, deck)
        };
        if let Some((mid, html, rows)) = edit {
            edit_card(&self.queue, chat_id, mid, html, rows);
        }
    }

    fn show_card(&self, deck_id: &str, chat_id: &str, note: Option<String>) {
        let Ok(db) = store::open_db(&self.server) else { return };
        let now = self.clock.now();
        let zone = user_timezone(&db);
        let today = today_ymd(now, zone.as_deref());
        let edit = {
            let mut decks = self.decks.lock().unwrap();
            let Some(deck) = decks.get_mut(deck_id, chat_id) else { return };
            deck.view = card_at(&db, &self.server.chats, deck, &today, note);
            self.prepare_edit_locked(&db, deck)
        };
        if let Some((mid, html, rows)) = edit {
            edit_card(&self.queue, chat_id, mid, html, rows);
        }
    }

    fn redraw(&self, deck_id: &str, chat_id: &str) {
        let Ok(db) = store::open_db(&self.server) else { return };
        let edit = {
            let mut decks = self.decks.lock().unwrap();
            let Some(deck) = decks.get_mut(deck_id, chat_id) else { return };
            self.prepare_edit_locked(&db, deck)
        };
        if let Some((mid, html, rows)) = edit {
            edit_card(&self.queue, chat_id, mid, html, rows);
        }
    }

    fn prepare_edit_locked(
        &self,
        db: &rusqlite::Connection,
        deck: &mut super::tasks_deck::Deck,
    ) -> Option<(i64, String, Vec<Value>)> {
        let mid = deck.message_id?;
        let (html, rows) = self.draw_locked(db, deck);
        Some((mid, html, rows))
    }

    fn draw_locked(&self, db: &rusqlite::Connection, deck: &mut super::tasks_deck::Deck) -> (String, Vec<Value>) {
        self.codes.drop_group(&deck.group());
        deck.seq += 1;
        let group = deck.group();
        let chat = deck.chat_id.clone();
        let codes = &self.codes;
        let key = |text: &str, press: TaskPress| -> Value {
            json!({
                "text": text,
                "callback_data": codes.mint(&chat, &group, Action::Task(press)),
            })
        };
        draw_deck(db, &self.server.chats, deck, &key, self.clock.now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::{
        digest::Cancel,
        telegram::{
            approval_cards::ApprovalCards,
            backend::Backend,
            card_replies::CardReplies,
            client::fake::{client, Fake},
            inbound::{
                tests::{FakeBackend, PORTS_LOCK},
                Deps, Inbound, TasksBridge,
            },
            ports::{self, BoxFut, ChatControl, DeliverWords, Delivered, Delivery, Lifecycle, Ports, SendRequest},
            send_queue::Options,
            state::{State, Store},
            task_created::TelegramTaskCreated,
            task_message::TelegramTaskMessages,
            voice::NoVoice,
        },
    };
    use crate::tasks::write::WriteActor;
    use std::{
        sync::atomic::{AtomicI64, Ordering},
        time::Duration,
    };

    struct FixedClock(Arc<AtomicI64>);
    impl Clock for FixedClock {
        fn now(&self) -> i64 {
            self.0.load(Ordering::Relaxed)
        }
        fn set_timer(&self, _f: Box<dyn FnOnce() + Send>, _ms: i64) -> Cancel {
            Box::new(|| {})
        }
    }

    #[derive(Default)]
    struct WordsControl {
        delivered: Mutex<Vec<DeliverWords>>,
        wrote: Mutex<Vec<String>>,
        answered: Mutex<Vec<(String, String, Value)>>,
        sent: Mutex<Vec<(String, String)>>,
    }
    impl ChatControl for WordsControl {
        fn send_user_message(&self, r: SendRequest) -> BoxFut<Result<Delivery, String>> {
            self.sent.lock().unwrap().push((r.session_id, r.text));
            Box::pin(async { Ok(Delivery::Started) })
        }
        fn cancel_turn(&self, _: &str, _: &'static str) -> BoxFut<bool> {
            Box::pin(async { false })
        }
        fn is_running(&self, _: &str) -> bool {
            false
        }
        fn deliver_user_words(&self, words: DeliverWords) -> BoxFut<Result<Delivered, String>> {
            let sid = words.target_session_id.clone();
            let cid = words.client_message_id.clone();
            self.delivered.lock().unwrap().push(words);
            Box::pin(async move { Ok(Delivered { session_id: sid, delivered: "started".into(), client_message_id: cid }) })
        }
        fn answer_approval(&self, sid: &str, rid: &str, ans: &Value, _: &'static str) -> BoxFut<Option<String>> {
            self.answered.lock().unwrap().push((sid.into(), rid.into(), ans.clone()));
            Box::pin(async { Some("answered".into()) })
        }
        fn user_wrote(&self, sid: &str) {
            self.wrote.lock().unwrap().push(sid.into());
        }
    }

    struct Rig {
        _dir: tempfile::TempDir,
        server: Server,
        inbound: Arc<Inbound>,
        fake: Arc<Fake>,
        control: Arc<WordsControl>,
        queue: SendQueue,
        now: Arc<AtomicI64>,
        created: Arc<TelegramTaskCreated>,
        approvals: ApprovalCards,
        lifecycle: tokio::sync::broadcast::Sender<Lifecycle>,
    }

    fn seed_ppm_task(server: &Server, project_key: &str, body: &Value, now: i64) -> Value {
        let mut db = store::open_db(server).unwrap();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
        let (id, _) = crate::tasks::write::create_row_with(&tx, project_key, body, now, &WriteActor::ppm_user()).unwrap();
        let task = store::showable_task(&tx, &server.chats, &id, "2026-11-16").unwrap();
        tx.commit().unwrap();
        task
    }

    fn setup_rig() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let db = store::open_db(&server).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('alpha','/p/alpha',0)", []).unwrap();
        db.execute("INSERT INTO task_projects(project_key,project_path,enabled,enabled_by) VALUES('/p/alpha','/p/alpha',1,'user')", []).unwrap();
        db.execute("INSERT INTO task_statuses(id,project_key,name,base_group,position) VALUES('s-todo','/p/alpha','To do','not_started',0)", []).unwrap();
        db.execute("INSERT INTO task_statuses(id,project_key,name,base_group,position) VALUES('s-doing','/p/alpha','In progress','active',1)", []).unwrap();
        db.execute("INSERT INTO task_statuses(id,project_key,name,base_group,closed_as,position) VALUES('s-done','/p/alpha','Done','closed','done',2)", []).unwrap();
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('mgr-alpha','alpha','Alpha Manager','2026-11-16T00:00:00Z')", []).unwrap();
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('child-1','alpha','Fix worker','2026-11-16T00:00:00Z')", []).unwrap();
        db.execute("INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at,telegram_detail) VALUES('/p/alpha','/p/alpha','mgr-alpha','claude','user',100,'full')", []).unwrap();
        drop(db);

        let fake = Fake::new();
        let backend = Arc::new(FakeBackend {
            allowed_user: Mutex::new(Some(5)),
            chats: Mutex::new(vec!["5".into()]),
            ..Default::default()
        });
        let control = Arc::new(WordsControl::default());
        let lifecycle = tokio::sync::broadcast::channel::<Lifecycle>(32).0;
        ports::install(Ports {
            control: control.clone(),
            lifecycle: lifecycle.clone(),
        });
        let c = Arc::new(client(&fake));
        let can = backend.clone();
        let queue = SendQueue::new(c.clone(), Options { can_send: Arc::new(move |ch| can.can_send(ch)), scale: |_| Duration::ZERO });
        let codes = Arc::new(Codes::system_clock());
        let now = Arc::new(AtomicI64::new(1_794_816_000_000));
        let clk: Arc<dyn Clock> = Arc::new(FixedClock(now.clone()));
        let now_fn = {
            let n = now.clone();
            Arc::new(move || n.load(Ordering::Relaxed))
        };
        let approvals = ApprovalCards::for_backend(
            queue.clone(),
            codes.clone(),
            Store::new(State::default(), Arc::new(|_| {})),
            backend.clone(),
            now_fn.clone(),
        );
        let tasks = TelegramTasks::with_clock(server.clone(), queue.clone(), codes.clone(), clk.clone());
        let created = TelegramTaskCreated::with_deps(
            server.clone(),
            queue.clone(),
            codes.clone(),
            backend.clone(),
            clk.clone(),
            Arc::new(|p, id| Some(format!("https://ppm.example.com/project/{p}?openTask={id}"))),
        );
        let (t_ref, c_ref) = (tasks.clone(), created.clone());
        let messages = TelegramTaskMessages::with_clock(
            server.clone(),
            queue.clone(),
            codes.clone(),
            clk,
            Arc::new(move |ch, mid| t_ref.task_at(ch, mid).or_else(|| c_ref.task_at(ch, mid))),
        );
        let tb = Arc::new(TasksBridge {
            server: server.clone(),
            tasks,
            created: created.clone(),
            messages,
        });
        let inbound = Inbound::new(Deps {
            approvals: approvals.clone(),
            desk: None,
            tasks: Some(tb),
            team: None,
            client: c,
            token: "1:x".into(),
            queue: queue.clone(),
            backend,
            codes,
            delivered: Arc::new(|_| {}),
            now_ms: now_fn,
            scale: |_| Duration::ZERO,
            voice: Arc::new(NoVoice),
            cards: Arc::new(CardReplies::none()),
            scrubber: None,
            uploads: None,
        });
        Rig { _dir: dir, server, inbound, fake, control, queue, now, created, approvals, lifecycle }
    }

    fn text_update(now_ms: i64, id: i64, text: &str, reply_to: Option<i64>) -> Value {
        let mut msg = json!({
            "message_id": id,
            "date": now_ms / 1000,
            "text": text,
            "chat": {"id": 5, "type": "private"},
            "from": {"id": 5}
        });
        if let Some(r) = reply_to {
            msg["reply_to_message"] = json!({"message_id": r});
        }
        json!({"update_id": id, "message": msg})
    }

    fn press_update(id: i64, code: &str, msg_id: i64) -> Value {
        json!({
            "update_id": id,
            "callback_query": {
                "id": format!("q{id}"),
                "data": code,
                "from": {"id": 5},
                "message": {"message_id": msg_id, "chat": {"id": 5, "type": "private"}}
            }
        })
    }

    fn btn_code(msg: &Value, needle: &str) -> String {
        msg["reply_markup"]["inline_keyboard"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_array)
            .flatten()
            .find(|b| b["text"].as_str().is_some_and(|t| t.contains(needle)))
            .unwrap_or_else(|| panic!("no button matching {needle:?} in {}", msg["reply_markup"]))
            ["callback_data"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    #[tokio::test]
    async fn created_task_card_edits_urgency_and_undo_soft_deletes() {
        use axum::{body::{to_bytes, Body}, http::{Request, StatusCode}, routing::post};
        use tower::ServiceExt;

        let _g = PORTS_LOCK.lock().await;
        let r = setup_rig();
        r.created.attach();
        tokio::task::yield_now().await;

        let mcp_token = "tok-asst-card-e2e";
        r.server.sessions_tokens.insert_test(
            mcp_token,
            crate::assistant::sessions::PROJECT,
            "asst-1",
        );
        let app = crate::tasks::routes()
            .route("/api/sessions-mcp", post(crate::specs::mcp::sessions))
            .with_state(r.server.clone());

        let call_mcp = |app: axum::Router, body: Value| async move {
            let req = Request::builder()
                .method("POST")
                .uri("/api/sessions-mcp")
                .header("authorization", format!("Bearer {mcp_token}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let resp = app.oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
            serde_json::from_slice::<Value>(&bytes).unwrap()
        };

        // 1. Ordinary PPM HTTP POST /api/tasks creates a task (user/ppm) and sends NO Telegram card.
        let http_req = Request::builder()
            .method("POST")
            .uri("/api/tasks")
            .header("content-type", "application/json")
            .body(Body::from(json!({"project":"alpha","title":"Ordinary PPM task","urgency":"today"}).to_string()))
            .unwrap();
        let http_resp = app.clone().oneshot(http_req).await.unwrap();
        assert_eq!(http_resp.status(), StatusCode::OK);
        let _ = r.lifecycle.send(Lifecycle::TurnEnded {
            session_id: "asst-1".into(),
            outcome: ports::Outcome::Done,
            error: None,
            cancelled_by: None,
            final_text: None,
            turn_still_running: false,
            origin: Some("telegram".into()),
            stop: None,
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        r.queue.when_idle().await;
        assert!(r.fake.sent("sendMessage").is_empty(), "ordinary PPM create must send no card");

        // 2. Unattended watch turn and browser WS turn via real ppm_task_create send NO Telegram card.
        for (origin, title) in [
            (crate::assistant::full_mode::TurnOrigin::Watch, "Unattended watch task"),
            (crate::assistant::full_mode::TurnOrigin::Ws, "Browser Assistant task"),
        ] {
            r.server.chats.set_test_origin(crate::assistant::sessions::PROJECT, "asst-1", Some(origin));
            let res = call_mcp(
                app.clone(),
                json!({
                    "jsonrpc":"2.0","id":1,"method":"tools/call",
                    "params":{"name":"ppm_task_create","arguments":{"project":"alpha","title":title}}
                }),
            )
            .await;
            assert_ne!(res["result"]["isError"], true, "{res}");
            let _ = r.lifecycle.send(Lifecycle::TurnEnded {
                session_id: "asst-1".into(),
                outcome: ports::Outcome::Done,
                error: None,
                cancelled_by: None,
                final_text: None,
                turn_still_running: false,
                origin: Some(origin.channel().into()),
                stop: None,
            });
            tokio::time::sleep(Duration::from_millis(30)).await;
            r.queue.when_idle().await;
            assert!(r.fake.sent("sendMessage").is_empty(), "{title} must send no card");
        }

        // 3. Qualifying Telegram-origin Assistant turn calling real /api/sessions-mcp ppm_task_create!
        r.server.chats.set_test_origin(
            crate::assistant::sessions::PROJECT,
            "asst-1",
            Some(crate::assistant::full_mode::TurnOrigin::Telegram),
        );
        let res = call_mcp(
            app.clone(),
            json!({
                "jsonrpc":"2.0","id":2,"method":"tools/call",
                "params":{
                    "name":"ppm_task_create",
                    "arguments":{"project":"alpha","title":"Ship release notes","urgency":"week","importance":"should"}
                }
            }),
        )
        .await;
        assert_ne!(res["result"]["isError"], true, "{res}");
        let task_id: String = store::open_db(&r.server)
            .unwrap()
            .query_row("SELECT id FROM tasks WHERE title='Ship release notes'", [], |row| row.get(0))
            .unwrap();

        // Card waits until the Assistant turn ends.
        tokio::time::sleep(Duration::from_millis(30)).await;
        r.queue.when_idle().await;
        assert!(r.fake.sent("sendMessage").is_empty());

        let _ = r.lifecycle.send(Lifecycle::TurnEnded {
            session_id: "asst-1".into(),
            outcome: ports::Outcome::Done,
            error: None,
            cancelled_by: None,
            final_text: None,
            turn_still_running: false,
            origin: Some("telegram".into()),
            stop: None,
        });
        for _ in 0..40 {
            if !r.fake.sent("sendMessage").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        r.queue.when_idle().await;
        let sent = r.fake.sent("sendMessage");
        assert_eq!(sent.len(), 1, "expected 1 Created Task Card");
        let card = sent.into_iter().next().unwrap();
        assert!(card["text"].as_str().unwrap().contains("Created in alpha"));
        assert!(card["text"].as_str().unwrap().contains("Ship release notes"));
        assert!(card["text"].as_str().unwrap().contains("The alpha manager will see it on its next turn."));

        // Press Urgency -> opens choices menu -> press Now -> updates DB.
        let urg_code = btn_code(&card, "Urgency");
        r.inbound.dispatch(press_update(10, &urg_code, 101));
        r.inbound.settle().await;
        r.queue.when_idle().await;
        let menu_edit = r.fake.sent("editMessageText").pop().unwrap();
        let now_code = btn_code(&menu_edit, "Now");
        r.inbound.dispatch(press_update(11, &now_code, 101));
        r.inbound.settle().await;
        r.queue.when_idle().await;
        let after_set = r.fake.sent("editMessageText").pop().unwrap();
        assert!(after_set["text"].as_str().unwrap().contains("<b>Now</b>"));

        // Press Undo -> soft deletes the task and strikes it through.
        let undo_code = btn_code(&after_set, "Undo");
        r.inbound.dispatch(press_update(12, &undo_code, 101));
        r.inbound.settle().await;
        r.queue.when_idle().await;
        let after_undo = r.fake.sent("editMessageText").pop().unwrap();
        assert!(after_undo["text"].as_str().unwrap().contains("Undone: the task was removed."));
        let db = store::open_db(&r.server).unwrap();
        let deleted_at: Option<i64> = db
            .query_row("SELECT deleted_at FROM tasks WHERE id=?", [&task_id], |row| row.get(0))
            .unwrap();
        assert!(deleted_at.is_some());
        r.created.detach();
    }

    #[tokio::test]
    async fn ask_manager_cancels_question_other_via_stop_typed_and_forwards_with_task_ref() {
        let _g = PORTS_LOCK.lock().await;
        let r = setup_rig();
        let now = r.now.load(Ordering::Relaxed);
        let task = seed_ppm_task(
            &r.server,
            "/p/alpha",
            &json!({"title": "Check payroll", "urgency": "now", "importance": "must"}),
            now,
        );
        let task_id = task["id"].as_str().unwrap().to_owned();

        // 1. Show a question card and arm its "✏️ Other" typed answer wait.
        r.approvals.shown(
            "5",
            "asst-1",
            &json!({
                "requestId": "q1",
                "tool": "AskUserQuestion",
                "input": {},
                "isQuestion": true,
                "questions": [{
                    "id": "q1",
                    "question": "Which branch?",
                    "options": [{"label": "main"}],
                    "multiSelect": false,
                    "allowsFreeText": true
                }]
            }),
        );
        r.queue.when_idle().await;
        let q_card = r.fake.sent("sendMessage").pop().unwrap();
        let other_code = btn_code(&q_card, "Other");
        r.inbound.dispatch(press_update(1, &other_code, 101));
        r.inbound.settle().await;
        r.queue.when_idle().await;
        assert!(r.fake.sent("sendMessage").last().unwrap()["text"].as_str().unwrap().contains("Type your answer"));

        // 2. Open `/tasks` and press `🤖 Ask manager` -> stops the question card's typed wait (`WaitEnded::Elsewhere`).
        r.inbound.dispatch(text_update(now, 2, "/tasks", None));
        r.inbound.settle().await;
        r.queue.when_idle().await;
        let deck_msg = r.fake.sent("sendMessage").pop().unwrap();
        let ask_code = btn_code(&deck_msg, "Ask manager");
        r.inbound.dispatch(press_update(3, &ask_code, 103));
        r.inbound.settle().await;
        r.queue.when_idle().await;

        let edits = r.fake.sent("editMessageText");
        assert!(
            edits.iter().any(|e| e["text"].as_str().unwrap().contains("No longer waiting: your next message goes elsewhere.")),
            "stop_typed must close the armed question prompt with WaitEnded::Elsewhere: {edits:?}"
        );

        // 3. Next plain message goes to the manager chat WITH `<ppm-taskref-v1>`, NOT to the question card.
        r.inbound.dispatch(text_update(now, 4, "fix period-13 filter", None));
        r.inbound.settle().await;
        r.queue.when_idle().await;
        assert!(r.control.answered.lock().unwrap().is_empty(), "question card must not steal the message");
        let delivered = r.control.delivered.lock().unwrap().clone();
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].target_session_id, "mgr-alpha");
        assert_eq!(delivered[0].text, "fix period-13 filter");
        assert_eq!(delivered[0].task_refs.len(), 1);
        assert_eq!(delivered[0].task_refs[0].task_id, task_id);
        assert_eq!(*r.control.wrote.lock().unwrap(), vec!["mgr-alpha".to_owned()]);
    }

    #[tokio::test]
    async fn message_about_handed_off_task_sends_to_child_chat_without_task_ref_and_reply_to_card_works() {
        let _g = PORTS_LOCK.lock().await;
        let r = setup_rig();
        let now = r.now.load(Ordering::Relaxed);
        let task = seed_ppm_task(
            &r.server,
            "/p/alpha",
            &json!({"title": "Worker fix", "urgency": "now", "importance": "must", "workingSessionId": "child-1"}),
            now,
        );
        assert_eq!(task["workingSessionId"], "child-1");

        r.inbound.dispatch(text_update(now, 10, "/tasks", None));
        r.inbound.settle().await;
        r.queue.when_idle().await;
        let deck_msg = r.fake.sent("sendMessage").pop().unwrap();
        // Handed-off task shows BOTH "Message about this task" and "Ask manager".
        let about_code = btn_code(&deck_msg, "Message about this task");
        let _ask_code = btn_code(&deck_msg, "Ask manager");

        // 1. Direct reply to the deck card (Fake assigns message_id 101 to first sendMessage) routes to child-1 without task_refs.
        r.inbound.dispatch(text_update(now, 11, "status update please", Some(101)));
        r.inbound.settle().await;
        r.queue.when_idle().await;
        {
            let delivered = r.control.delivered.lock().unwrap();
            assert_eq!(delivered.len(), 1);
            assert_eq!(delivered[0].target_session_id, "child-1");
            assert!(delivered[0].task_refs.is_empty(), "child chat works on this task alone, no task_refs block");
        }

        // 2. Pressing "Message about this task" arms child-1 explicitly; next message goes to child-1.
        r.inbound.dispatch(press_update(12, &about_code, 101));
        r.inbound.settle().await;
        r.queue.when_idle().await;
        r.inbound.dispatch(text_update(now, 13, "also run tests", None));
        r.inbound.settle().await;
        r.queue.when_idle().await;
        {
            let delivered = r.control.delivered.lock().unwrap();
            assert_eq!(delivered.len(), 2);
            assert_eq!(delivered[1].target_session_id, "child-1");
            assert_eq!(delivered[1].text, "also run tests");
            assert!(delivered[1].task_refs.is_empty());
        }
    }
}
