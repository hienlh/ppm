//! Writing to the chat working on a task (or to the project's manager chat) from Telegram
//! (`assistant-telegram-task-message.ts`).
use super::{
    buttons::Codes,
    card_format::{clean as clean_raw, one_line, Detail},
    card_relay::SystemClock,
    inbound::Action,
    ports::{self, DeliverWords, Delivery},
    send_queue::{send_message_task, Message, SendQueue, SendTaskOptions},
    task_common::{edit_card, TaskOp, TaskPress},
    tasks_deck::{format_task_ref, today_ymd, user_timezone},
    tasks_deck_draw::KeyMaker,
};
use crate::{
    assistant::{
        digest::{Cancel, Clock},
        forward_blocks::UserWords,
        task_words_followup::{
            self, TaskChatKind, TaskChatLabel, TaskFollowupContext, TaskRefBrief,
        },
    },
    notifications::format::{escape_html, truncate_text},
    tasks::store,
    Server,
};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

pub const TASK_MESSAGE_WINDOW_MS: i64 = 10 * 60_000;
pub const MESSAGE_ABOUT_TASK_LABEL: &str = "💬 Message about this task";
pub const ASK_MANAGER_LABEL: &str = "🤖 Ask manager";
const ARMED_CHATS_MAX: usize = 100;
const TITLE_MAX: usize = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskWordsTo {
    Working,
    Manager,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskWordsAim {
    pub task_id: String,
    pub to: TaskWordsTo,
}

/// The buttons a task card carries for writing about it (`taskWordsButtons`).
pub fn task_words_buttons(db: &Connection, ref_id: &str, key: KeyMaker<'_>, task: &Value) -> Vec<Value> {
    let task_id = task["id"].as_str().unwrap_or_default().to_owned();
    let project_key = task["projectKey"].as_str().unwrap_or_default();
    let mut about_press = TaskPress::op(ref_id, TaskOp::About);
    about_press.task_id = Some(task_id.clone());
    let about = key(MESSAGE_ABOUT_TASK_LABEL, about_press);
    let Some(manager) = store::manager_chat(db, project_key) else {
        return vec![about];
    };
    let mut ask_press = TaskPress::op(ref_id, TaskOp::Ask);
    ask_press.task_id = Some(task_id);
    let ask = key(ASK_MANAGER_LABEL, ask_press);
    let working = task["workingSessionId"].as_str().filter(|s| !s.is_empty());
    let handed_off = working.is_some_and(|sid| sid != manager.session_id);
    if handed_off {
        vec![about, ask]
    } else {
        vec![ask]
    }
}

#[derive(Clone, Debug)]
pub struct TaskChat {
    pub session_id: String,
    pub provider_id: String,
    pub project_key: String,
    pub project_name: String,
    pub project_path: String,
    pub kind: TaskChatKind,
    pub chat_title: Option<String>,
    pub detail: Detail,
    pub reference: String,
    pub title: String,
}

/// Resolves which chat receives words about `task`, or why nobody can take them.
pub fn task_chat_for(db: &Connection, task: &Value, to: TaskWordsTo) -> Result<TaskChat, String> {
    let project_key = task["projectKey"].as_str().unwrap_or_default();
    let manager = store::manager_chat(db, project_key);
    let (session_id, info) = match to {
        TaskWordsTo::Manager => {
            let Some(mgr) = manager.as_ref() else {
                return Err("This task's project has no manager chat. Start one in PPM.".into());
            };
            let Some(info) = store::session_info(db, &mgr.session_id) else {
                return Err("The project's manager chat was deleted. Pick another in PPM.".into());
            };
            (mgr.session_id.clone(), info)
        }
        TaskWordsTo::Working => {
            let assigned = task["workingSessionId"].as_str().filter(|s| !s.is_empty());
            let Some(sid) = assigned.or_else(|| manager.as_ref().map(|m| m.session_id.as_str())) else {
                return Err("No chat works on this task and its project has no manager chat. Start one in PPM.".into());
            };
            let Some(info) = store::session_info(db, sid) else {
                return Err("The chat working on this task was deleted. Pick another in PPM.".into());
            };
            (sid.to_owned(), info)
        }
    };
    let project_path = store::project_path_for_key(db, project_key);
    if project_path.is_empty() {
        return Err("This task's project is no longer in PPM.".into());
    }
    let project_name = store::project_name_for_key(db, project_key);
    let is_manager = to == TaskWordsTo::Manager
        || manager.as_ref().is_some_and(|m| m.session_id == session_id);
    let chat_title = if is_manager {
        None
    } else {
        let trimmed = info.title.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    };
    let provider_id = if info.provider_id.is_empty() {
        "claude".to_owned()
    } else {
        info.provider_id
    };
    Ok(TaskChat {
        session_id,
        provider_id,
        project_key: project_key.to_owned(),
        project_name: project_name.clone(),
        project_path,
        kind: if is_manager { TaskChatKind::Manager } else { TaskChatKind::Child },
        chat_title,
        detail: store::task_detail(db, project_key),
        reference: format_task_ref(task["number"].as_i64().unwrap_or(0), &project_name),
        title: task["title"].as_str().unwrap_or_default().to_owned(),
    })
}

fn clean(text: &str, max: usize) -> String {
    let mut hidden = 0usize;
    clean_raw(&truncate_text(&one_line(text), max), &mut hidden)
}

/// `"the <b>ppm</b> manager chat"`, `"the chat <b>“Fix login”</b> working on it"`, or `"the chat working on it"`.
pub fn chat_label_html(kind: TaskChatKind, project_name: &str, chat_title: Option<&str>, detail: Detail) -> String {
    if kind == TaskChatKind::Manager {
        return format!("the <b>{}</b> manager chat", clean(project_name, 60));
    }
    if detail == Detail::Full {
        if let Some(title) = chat_title.filter(|t| !t.trim().is_empty()) {
            return format!("the chat <b>“{}”</b> working on it", clean(title, 80));
        }
    }
    "the chat working on it".into()
}

pub fn task_label_html(reference: &str, title: &str) -> String {
    format!("<code>{}</code> · <b>{}</b>", clean(reference, 60), clean(title, TITLE_MAX))
}

pub fn armed_html(chat: &TaskChat, minutes: i64) -> String {
    format!(
        "💬 Your next message goes to {}, about {}.\n\
         <i>Send it within {minutes} minutes, or press Cancel. Commands still go to the Assistant.</i>",
        chat_label_html(chat.kind, &chat.project_name, chat.chat_title.as_deref(), chat.detail),
        task_label_html(&chat.reference, &chat.title)
    )
}

pub fn sent_html(chat: &TaskChat) -> String {
    format!(
        "✅ Sent to {}, about {}.",
        chat_label_html(chat.kind, &chat.project_name, chat.chat_title.as_deref(), chat.detail),
        task_label_html(&chat.reference, &chat.title)
    )
}

pub fn not_sent_html(reference: &str, title: &str, error: &str) -> String {
    format!(
        "⚠️ Not sent about {}: {}",
        task_label_html(reference, title),
        escape_html(&truncate_text(error, 200))
    )
}

pub fn cancelled_html(reference: &str, title: &str, why: &str) -> String {
    format!("<i>{why}</i> Nothing was sent about {}.", task_label_html(reference, title))
}

pub struct TaskWordsMessage {
    pub text: String,
    pub message_id: i64,
    pub reply_to_message_id: Option<i64>,
    pub not_the_users: bool,
    pub has_photo: bool,
    pub voice: Option<Value>,
    /// Files sent with the words, already saved by the bridge (`documents.rs`).
    pub files: Vec<super::documents::SentFile>,
}

struct Armed {
    id: String,
    task_id: String,
    to: TaskWordsTo,
    chat: TaskChat,
    prompt_message_id: Option<i64>,
    expires_at: i64,
    cancel_timer: Option<Cancel>,
}

pub type TaskAtFn = Arc<dyn Fn(&str, i64) -> Option<String> + Send + Sync>;

pub struct TelegramTaskMessages {
    server: Server,
    queue: SendQueue,
    codes: Arc<Codes<Action>>,
    clock: Arc<dyn Clock>,
    task_at: TaskAtFn,
    armed: Mutex<HashMap<String, Armed>>,
    armed_order: Mutex<Vec<String>>,
    prompts: Mutex<HashMap<String, TaskWordsAim>>,
    prompts_order: Mutex<Vec<String>>,
}

impl TelegramTaskMessages {
    pub fn new(
        server: Server,
        queue: SendQueue,
        codes: Arc<Codes<Action>>,
        task_at: TaskAtFn,
    ) -> Arc<Self> {
        Self::with_clock(server, queue, codes, Arc::new(SystemClock), task_at)
    }

    pub fn with_clock(
        server: Server,
        queue: SendQueue,
        codes: Arc<Codes<Action>>,
        clock: Arc<dyn Clock>,
        task_at: TaskAtFn,
    ) -> Arc<Self> {
        Arc::new(Self {
            server,
            queue,
            codes,
            clock,
            task_at,
            armed: Mutex::default(),
            armed_order: Mutex::default(),
            prompts: Mutex::default(),
            prompts_order: Mutex::default(),
        })
    }

    /// The task a message to `chat_id` is about and where it goes; `None` when meant for the Assistant.
    pub fn wants(&self, chat_id: &str, reply_to: Option<i64>) -> Option<TaskWordsAim> {
        if let Some(mid) = reply_to {
            if let Some(aim) = self.aim_of_message(chat_id, mid) {
                return Some(aim);
            }
        }
        let armed = self.armed.lock().unwrap();
        let a = armed.get(chat_id)?;
        (self.clock.now() < a.expires_at).then(|| TaskWordsAim { task_id: a.task_id.clone(), to: a.to })
    }

    fn aim_of_message(&self, chat_id: &str, message_id: i64) -> Option<TaskWordsAim> {
        let key = format!("{chat_id}:{message_id}");
        if let Some(aim) = self.prompts.lock().unwrap().get(&key).cloned() {
            return Some(aim);
        }
        let card = (self.task_at)(chat_id, message_id)?;
        Some(TaskWordsAim { task_id: card, to: TaskWordsTo::Working })
    }

    /// Sends a message `wants` aimed at a task, answering the user either way.
    pub async fn take(&self, chat_id: &str, m: TaskWordsMessage, aim: TaskWordsAim) {
        let live_prompt_id = {
            let armed = self.armed.lock().unwrap();
            armed
                .get(chat_id)
                .filter(|a| a.task_id == aim.task_id && a.to == aim.to)
                .map(|a| a.prompt_message_id)
        };
        if m.not_the_users {
            self.say(
                chat_id,
                "A forwarded message is someone else's words, so it was not sent to the task's chat. Type your own message.",
                false,
            );
            return;
        }
        if m.text.trim().is_empty() && m.files.is_empty() {
            self.say(chat_id, "Only text and files go to a task's chat. Write your message as text.", false);
            return;
        }
        if live_prompt_id.is_some() {
            self.disarm(chat_id);
        }
        let (ok, html) = self.send_words(chat_id, &aim, &m).await;
        // A file that did not reach the task's chat is named by nothing.
        if !ok {
            super::documents::discard_stored_files(&m.files, &super::documents::uploads_dir(&self.server.home));
        }
        if m.has_photo && ok {
            self.say(chat_id, "The photo was not sent: only text goes to a task's chat.", false);
        }
        if let Some(Some(mid)) = live_prompt_id {
            edit_card(&self.queue, chat_id, mid, html, Vec::new());
        } else {
            self.say(chat_id, &html, true);
        }
    }

    /// Handles `about`, `ask`, or `about_cancel` button presses; returns the toast.
    pub fn press(self: &Arc<Self>, chat_id: &str, press: &TaskPress, group: &str) -> String {
        if press.op == TaskOp::AboutCancel {
            self.codes.drop_group(group);
            let removed = {
                let armed = self.armed.lock().unwrap();
                armed
                    .get(chat_id)
                    .filter(|a| a.id == press.ref_id)
                    .map(|a| (a.prompt_message_id, a.chat.reference.clone(), a.chat.title.clone()))
            };
            let Some((mid, reference, title)) = removed else {
                return "This button is no longer valid.".into();
            };
            self.disarm(chat_id);
            if let Some(mid) = mid {
                edit_card(&self.queue, chat_id, mid, cancelled_html(&reference, &title, "Cancelled."), Vec::new());
            }
            return "Cancelled".into();
        }
        let Some(task_id) = press.task_id.as_deref() else {
            return "This button is no longer valid.".into();
        };
        let to = match press.op {
            TaskOp::About => TaskWordsTo::Working,
            TaskOp::Ask => TaskWordsTo::Manager,
            _ => return "This button is no longer valid.".into(),
        };
        self.arm(chat_id, TaskWordsAim { task_id: task_id.to_owned(), to })
    }

    pub fn remember(&self, chat_id: &str, message_id: i64, task_id: &str, to: TaskWordsTo) {
        let key = format!("{chat_id}:{message_id}");
        let mut prompts = self.prompts.lock().unwrap();
        let mut order = self.prompts_order.lock().unwrap();
        while prompts.len() >= ARMED_CHATS_MAX * 5 {
            if let Some(oldest) = order.first().cloned() {
                order.remove(0);
                prompts.remove(&oldest);
            } else {
                break;
            }
        }
        prompts.insert(key.clone(), TaskWordsAim { task_id: task_id.to_owned(), to });
        order.retain(|k| k != &key);
        order.push(key);
    }

    pub fn forget_chat(&self, chat_id: &str) {
        self.disarm(chat_id);
        let prefix = format!("{chat_id}:");
        self.prompts.lock().unwrap().retain(|k, _| !k.starts_with(&prefix));
        self.prompts_order.lock().unwrap().retain(|k| !k.starts_with(&prefix));
    }

    pub fn stop(&self) {
        let chats: Vec<String> = self.armed.lock().unwrap().keys().cloned().collect();
        for c in chats {
            self.disarm(&c);
        }
        self.prompts.lock().unwrap().clear();
        self.prompts_order.lock().unwrap().clear();
    }

    fn arm(self: &Arc<Self>, chat_id: &str, aim: TaskWordsAim) -> String {
        let Ok(db) = store::open_db(&self.server) else {
            return "Something went wrong; see PPM's log.".into();
        };
        let now = self.clock.now();
        let zone = user_timezone(&db);
        let today = today_ymd(now, zone.as_deref());
        let Some(task) = store::showable_task(&db, &self.server.chats, &aim.task_id, &today) else {
            return "This task is no longer there.".into();
        };
        let chat = match task_chat_for(&db, &task, aim.to) {
            Ok(c) => c,
            Err(e) => return truncate_text(&e, 190),
        };
        let prev_edit = {
            let armed = self.armed.lock().unwrap();
            armed.get(chat_id).and_then(|p| {
                let mid = p.prompt_message_id?;
                if p.task_id == aim.task_id && p.to == aim.to {
                    return None;
                }
                let why = if p.task_id != aim.task_id {
                    "You picked another task."
                } else {
                    "You picked another chat."
                };
                Some((mid, cancelled_html(&p.chat.reference, &p.chat.title, why)))
            })
        };
        self.disarm(chat_id);
        if let Some((mid, html)) = prev_edit {
            edit_card(&self.queue, chat_id, mid, html, Vec::new());
        }
        loop {
            let oldest = {
                let armed = self.armed.lock().unwrap();
                if armed.len() < ARMED_CHATS_MAX {
                    None
                } else {
                    self.armed_order.lock().unwrap().first().cloned()
                }
            };
            match oldest {
                Some(old_chat) => self.disarm(&old_chat),
                None => break,
            }
        }
        let id = format!("about-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        let expires_at = now + TASK_MESSAGE_WINDOW_MS;
        let (me_exp, chat_exp, id_exp) = (self.clone(), chat_id.to_owned(), id.clone());
        let cancel_timer = self.clock.set_timer(
            Box::new(move || me_exp.expire(&chat_exp, &id_exp)),
            TASK_MESSAGE_WINDOW_MS,
        );
        let group = format!("{id}:cancel");
        let cancel_code = self.codes.mint(chat_id, &group, Action::Task(TaskPress::op(&id, TaskOp::AboutCancel)));
        let html = armed_html(&chat, (TASK_MESSAGE_WINDOW_MS + 30_000) / 60_000);
        let toast = if aim.to == TaskWordsTo::Manager {
            format!("Your next message goes to the manager chat, about {}", chat.reference)
        } else {
            format!("Your next message goes to the chat working on {}", chat.reference)
        };
        {
            let mut armed = self.armed.lock().unwrap();
            let mut order = self.armed_order.lock().unwrap();
            armed.insert(
                chat_id.to_owned(),
                Armed {
                    id: id.clone(),
                    task_id: aim.task_id.clone(),
                    to: aim.to,
                    chat,
                    prompt_message_id: None,
                    expires_at,
                    cancel_timer: Some(cancel_timer),
                },
            );
            order.retain(|c| c != chat_id);
            order.push(chat_id.to_owned());
        }
        let mut opts = SendTaskOptions::new("task message prompt");
        let (me_s, chat_s, id_s, tid_s, to_s) =
            (self.clone(), chat_id.to_owned(), id.clone(), aim.task_id, aim.to);
        opts.on_sent = Some(Arc::new(move |message_id, _| {
            if let Some(a) = me_s.armed.lock().unwrap().get_mut(&chat_s) {
                if a.id == id_s {
                    a.prompt_message_id = Some(message_id);
                }
            }
            me_s.remember(&chat_s, message_id, &tid_s, to_s);
        }));
        let (me_d, chat_d, id_d) = (self.clone(), chat_id.to_owned(), id);
        opts.on_dropped = Some(Arc::new(move |_| {
            let should = me_d
                .armed
                .lock()
                .unwrap()
                .get(&chat_d)
                .is_some_and(|a| a.id == id_d);
            if should {
                me_d.disarm(&chat_d);
            }
        }));
        self.queue.enqueue(
            chat_id,
            send_message_task(
                &self.queue,
                chat_id,
                Message {
                    html,
                    markup: Some(json!({"inline_keyboard":[[{"text":"Cancel","callback_data":cancel_code}]]})),
                    fallback_html: None,
                    reply_to: None,
                },
                opts,
            ),
        );
        truncate_text(&toast, 190)
    }

    fn expire(&self, chat_id: &str, armed_id: &str) {
        let info = {
            let mut armed = self.armed.lock().unwrap();
            let Some(a) = armed.get_mut(chat_id) else { return };
            if a.id != armed_id {
                return;
            }
            a.cancel_timer = None;
            (a.prompt_message_id, a.chat.reference.clone(), a.chat.title.clone())
        };
        self.disarm(chat_id);
        if let Some(mid) = info.0 {
            edit_card(&self.queue, chat_id, mid, cancelled_html(&info.1, &info.2, "Not waiting any more."), Vec::new());
        }
    }

    fn disarm(&self, chat_id: &str) {
        let removed = self.armed.lock().unwrap().remove(chat_id);
        self.armed_order.lock().unwrap().retain(|c| c != chat_id);
        if let Some(mut armed) = removed {
            if let Some(cancel) = armed.cancel_timer.take() {
                cancel();
            }
            self.codes.drop_group(&format!("{}:cancel", armed.id));
        }
    }

    async fn send_words(&self, chat_id: &str, aim: &TaskWordsAim, m: &TaskWordsMessage) -> (bool, String) {
        let now = self.clock.now();
        let link_base = super::path_links::link_base(&self.server)
            .await
            .unwrap_or_else(|| format!("http://localhost:{}", crate::notifications::port()));
        let (chat, task_ref, main_session) = {
            let Ok(db) = store::open_db(&self.server) else {
                return (false, "⚠️ Not sent: PPM could not read its database.".into());
            };
            let zone = user_timezone(&db);
            let today = today_ymd(now, zone.as_deref());
            let Some(task) = store::showable_task(&db, &self.server.chats, &aim.task_id, &today) else {
                return (false, "⚠️ Not sent: that task is no longer there.".into());
            };
            let chat = match task_chat_for(&db, &task, aim.to) {
                Ok(c) => c,
                Err(e) => {
                    let pname = store::project_name_for_key(&db, task["projectKey"].as_str().unwrap_or_default());
                    let r = format_task_ref(task["number"].as_i64().unwrap_or(0), &pname);
                    return (false, not_sent_html(&r, task["title"].as_str().unwrap_or_default(), &e));
                }
            };
            let task_ref = match store::resolve_task_ref(&db, &self.server.chats, &aim.task_id, None, true, &link_base, &today) {
                Ok(r) => r,
                Err(e) => return (false, not_sent_html(&chat.reference, &chat.title, &e)),
            };
            let main_session = crate::assistant::sessions::main_id(&db).ok().flatten();
            (chat, task_ref, main_session)
        };
        let Some(ports) = ports::get() else {
            return (false, not_sent_html(&chat.reference, &chat.title, "PPM's chat service is not running"));
        };
        let client_message_id = format!("card-{}", uuid::Uuid::new_v4());
        let followup_ctx = TaskFollowupContext {
            chat_id: chat_id.to_owned(),
            message_id: m.message_id,
            reply_to: m.reply_to_message_id,
            task_ref: TaskRefBrief {
                task_id: task_ref.task_id.clone(),
                reference: task_ref.reference.clone(),
                title: task_ref.title.clone(),
            },
            chat: TaskChatLabel {
                kind: chat.kind,
                chat_title: chat.chat_title.clone(),
                detail: chat.detail,
                project_key: chat.project_key.clone(),
                project_name: chat.project_name.clone(),
                provider_id: chat.provider_id.clone(),
            },
        };
        let following = task_words_followup::tracker().map(|t| {
            t.expect(client_message_id.clone(), chat.session_id.clone(), followup_ctx)
        });
        let task_ref_id = task_ref.task_id.clone();
        let task_ref_code = task_ref.reference.clone();
        let words = DeliverWords {
            target_session_id: chat.session_id.clone(),
            provider_id: chat.provider_id.clone(),
            project_name: chat.project_name.clone(),
            project_path: chat.project_path.clone(),
            text: m.text.clone(),
            images: Vec::new(),
            voice: m.voice.clone(),
            files: m.files.clone(),
            user_words: UserWords {
                card_id: None,
                channel: "telegram".into(),
                at_ms: now,
                draft_sha256: None,
                draft_to: None,
                ok: false,
                choice: None,
            },
            card_context: None,
            task_refs: if chat.kind == TaskChatKind::Manager { vec![task_ref] } else { Vec::new() },
            supersede: false,
            client_message_id,
        };
        match ports.control.deliver_user_words(words).await {
            Ok(delivered) => {
                if let Some(f) = &following {
                    f.attach(match delivered.delivered.as_str() {
                        "inserted" => Some(Delivery::Inserted),
                        "queued" => Some(Delivery::Queued),
                        "started" => Some(Delivery::Started),
                        _ => None,
                    });
                }
                ports.control.user_wrote(&delivered.session_id);
                ports.control.note_device(&delivered.session_id, &json!({"channel":"telegram","telegramChatId":chat_id}));
                let mut trace = json!({
                    "taskId": task_ref_id,
                    "channel": "telegram",
                    "telegramChatId": chat_id,
                });
                if m.voice.is_some() {
                    trace["voice"] = json!(true);
                }
                ports.control.server_trace(&delivered.session_id, &chat.provider_id, "user_words_forwarded", &trace);
                if let Some(main) = main_session {
                    crate::assistant::card_notes::note_card_answered(
                        &main,
                        crate::assistant::card_notes::CardAnswerNote::Task {
                            at: self.clock.now(),
                            channel: crate::assistant::card_notes::NoteChannel::Telegram,
                            task_ref: task_ref_code,
                            task_id: task_ref_id,
                            project_name: chat.project_name.clone(),
                            voice: m.voice.is_some(),
                            to_child: chat.kind != TaskChatKind::Manager,
                        },
                    );
                }
                (true, sent_html(&chat))
            }
            Err(err) => {
                if let Some(f) = &following {
                    f.abandon();
                }
                (false, not_sent_html(&chat.reference, &chat.title, &err))
            }
        }
    }

    fn say(&self, chat_id: &str, text: &str, trusted_html: bool) {
        let html = if trusted_html { text.to_owned() } else { escape_html(text) };
        self.queue.enqueue(
            chat_id,
            send_message_task(
                &self.queue,
                chat_id,
                Message { html, markup: None, fallback_html: None, reply_to: None },
                SendTaskOptions::new("task message"),
            ),
        );
    }
}
