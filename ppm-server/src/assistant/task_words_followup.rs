//! The answer to words the user sent a task's chat from Telegram ("💬 Message about this task",
//! "🤖 Ask manager", or a reply to a task card), sent back to Telegram under the user's message
//! (TS `services/assistant-cards/task-words-followup.ts`).
use super::{
    card_followup::followup_outcome,
    card_followup_tracker::*,
    card_store,
    telegram::{
        card_format::Detail,
        ports::{self, Delivery, Lifecycle},
    },
};
use crate::Server;
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskChatKind {
    Manager,
    Child,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskChatLabel {
    pub kind: TaskChatKind,
    pub chat_title: Option<String>,
    pub detail: Detail,
    pub project_key: String,
    pub project_name: String,
    pub provider_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskRefBrief {
    pub task_id: String,
    pub reference: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TaskFollowupContext {
    pub chat_id: String,
    pub message_id: i64,
    pub reply_to: Option<i64>,
    pub task_ref: TaskRefBrief,
    pub chat: TaskChatLabel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskWaitingFor {
    Approval,
    Question,
    Ppm,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TaskFollowupKind {
    Answer { text: String, overflow: bool },
    Cards { cards: Vec<NewCard> },
    Waiting { waiting_for: TaskWaitingFor },
    Stopped,
    Failed { error: String },
    Unclear,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TaskFollowupDelivery {
    pub context: TaskFollowupContext,
    pub session_id: String,
    pub replied_at: i64,
    pub kind: TaskFollowupKind,
}

pub trait TaskFollowupSink: Send + Sync {
    fn send(&self, delivery: TaskFollowupDelivery);
}

const MAX_FOLLOWED: usize = 200;
const MAX_AGE_MS: i64 = 12 * 60 * 60_000;

struct Followed {
    id: String,
    context: TaskFollowupContext,
    at: i64,
    told: bool,
}

pub trait TaskWordsDeps: Send + Sync + 'static {
    fn canonical(&self, session_id: &str) -> String;
    fn is_idle(&self, session_id: &str) -> bool;
    fn turn_id(&self, session_id: &str) -> Option<String>;
    fn now(&self) -> i64;
    fn set_timer(&self, f: Box<dyn FnOnce() + Send>, ms: i64) -> Cancel;
    fn sink(&self) -> Option<Arc<dyn TaskFollowupSink>>;
    fn card_showing(&self, _session_id: &str) -> Option<TaskWaitingFor> {
        None
    }
    fn scrub(&self, text: &str) -> String {
        text.to_owned()
    }
}

struct BridgeDeps {
    deps: Arc<dyn TaskWordsDeps>,
    followed: Arc<Mutex<Vec<Followed>>>,
}

impl BridgeDeps {
    fn hand_on(&self, delivery: TaskFollowupDelivery) {
        let Some(sink) = self.deps.sink() else { return };
        let task_ref = delivery.context.task_ref.reference.clone();
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sink.send(delivery))).is_err() {
            log_warn!("assistant", "task {task_ref}: the chat's answer could not be handed on");
        }
    }

    fn take_followed(&self, id: &str) -> Option<Followed> {
        let mut list = self.followed.lock().unwrap();
        let pos = list.iter().position(|f| f.id == id)?;
        Some(list.remove(pos))
    }
}

impl Deps for BridgeDeps {
    fn canonical(&self, session_id: &str) -> String {
        self.deps.canonical(session_id)
    }
    fn is_idle(&self, session_id: &str) -> bool {
        self.deps.is_idle(session_id)
    }
    fn turn_id(&self, session_id: &str) -> Option<String> {
        self.deps.turn_id(session_id)
    }
    fn now(&self) -> i64 {
        self.deps.now()
    }
    fn set_timer(&self, f: Box<dyn FnOnce() + Send>, ms: i64) -> Cancel {
        self.deps.set_timer(f, ms)
    }
    fn deliver(&self, result: FollowupResult) {
        let Some(f) = self.take_followed(&result.card_id) else { return };
        let kind = if result.stopped {
            match result.error.filter(|e| !e.is_empty()) {
                Some(err) => TaskFollowupKind::Failed { error: self.deps.scrub(&err) },
                None => TaskFollowupKind::Stopped,
            }
        } else if !result.new_cards.is_empty() && result.text.trim().is_empty() {
            TaskFollowupKind::Cards {
                cards: result
                    .new_cards
                    .into_iter()
                    .map(|c| NewCard { id: c.id, title: self.deps.scrub(&c.title) })
                    .collect(),
            }
        } else {
            let text = self.deps.scrub(&result.text);
            log_info!("assistant", "task {}: the chat answered the user's Telegram message ({} chars)",
                f.context.task_ref.reference,
                text.chars().count()
            );
            TaskFollowupKind::Answer { text, overflow: result.overflow }
        };
        self.hand_on(TaskFollowupDelivery {
            context: f.context,
            session_id: result.session_id,
            replied_at: result.replied_at,
            kind,
        });
    }
    fn wants_unanswered(&self) -> bool {
        true
    }
    fn on_unanswered(&self, reply: Unanswered) {
        let Some(f) = self.take_followed(&reply.card_id) else { return };
        log_info!("assistant", "task {}: another turn ran before the chat's answer could be told apart; pointing at the chat",
            f.context.task_ref.reference
        );
        self.hand_on(TaskFollowupDelivery {
            context: f.context,
            session_id: reply.session_id,
            replied_at: reply.replied_at,
            kind: TaskFollowupKind::Unclear,
        });
    }
}

#[derive(Clone)]
pub struct TaskWordsFollowups {
    deps: Arc<dyn TaskWordsDeps>,
    followed: Arc<Mutex<Vec<Followed>>>,
    tracker: FollowupTracker,
}

pub struct TaskWordsHandle {
    parent: TaskWordsFollowups,
    client_message_id: String,
    session_id: String,
    inner: FollowupHandle,
}

impl TaskWordsHandle {
    pub fn attach(&self, delivered: Option<Delivery>) {
        self.inner.attach(delivered);
        if delivered == Some(Delivery::Queued) {
            let canonical = self.parent.deps.canonical(&self.session_id);
            if let Some(card) = self.parent.deps.card_showing(&canonical) {
                self.parent.tell_waiting_by_id(&self.client_message_id, &self.session_id, card);
            }
        }
    }

    pub fn abandon(&self) {
        self.parent
            .followed
            .lock()
            .unwrap()
            .retain(|f| f.id != self.client_message_id);
        self.inner.abandon();
    }
}

impl TaskWordsFollowups {
    pub fn new(deps: Arc<dyn TaskWordsDeps>) -> Self {
        let followed = Arc::new(Mutex::new(Vec::new()));
        let bridge = Arc::new(BridgeDeps { deps: deps.clone(), followed: followed.clone() });
        let config = Config { deliver_empty: true, ..Config::default() };
        let tracker = FollowupTracker::new(bridge, config);
        Self { deps, followed, tracker }
    }

    fn prune(&self) {
        let now = self.deps.now();
        let mut list = self.followed.lock().unwrap();
        list.retain(|f| now - f.at <= MAX_AGE_MS);
        while list.len() >= MAX_FOLLOWED {
            list.remove(0);
        }
    }

    fn hand_on(&self, delivery: TaskFollowupDelivery) {
        let Some(sink) = self.deps.sink() else { return };
        let task_ref = delivery.context.task_ref.reference.clone();
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sink.send(delivery))).is_err() {
            log_warn!("assistant", "task {task_ref}: the chat's answer could not be handed on");
        }
    }

    fn tell_waiting_by_id(&self, id: &str, session_id: &str, waiting_for: TaskWaitingFor) {
        let delivery = {
            let mut list = self.followed.lock().unwrap();
            let Some(f) = list.iter_mut().find(|f| f.id == id) else { return };
            if f.told {
                return;
            }
            f.told = true;
            TaskFollowupDelivery {
                context: f.context.clone(),
                session_id: self.deps.canonical(session_id),
                replied_at: f.at,
                kind: TaskFollowupKind::Waiting { waiting_for },
            }
        };
        self.hand_on(delivery);
    }

    pub fn expect(&self, client_message_id: String, session_id: String, context: TaskFollowupContext) -> TaskWordsHandle {
        self.prune();
        let origin = Origin::Telegram {
            chat_id: context.chat_id.clone(),
            reply_to: context.reply_to,
            message_id: Some(context.message_id),
        };
        {
            let mut list = self.followed.lock().unwrap();
            list.retain(|f| f.id != client_message_id);
            list.push(Followed { id: client_message_id.clone(), context, at: self.deps.now(), told: false });
        }
        let inner = self.tracker.expect(Expect {
            card_id: client_message_id.clone(),
            client_message_id: client_message_id.clone(),
            origin,
            session_id: session_id.clone(),
            reply: None,
        });
        TaskWordsHandle { parent: self.clone(), client_message_id, session_id, inner }
    }

    pub fn on_stream(&self, session_id: &str, event: &serde_json::Value) {
        self.tracker.on_stream(session_id, event);
    }

    pub fn on_turn_ended(&self, session_id: &str, how: TurnEnd) {
        self.tracker.on_turn_ended(session_id, how);
    }

    pub fn on_card_shown(&self, session_id: &str, waiting_for: TaskWaitingFor) {
        if self.followed.lock().unwrap().is_empty() {
            return;
        }
        let answering = self.tracker.answering(Some(session_id));
        if answering.is_empty() {
            return;
        }
        let to_tell: Vec<String> = {
            let list = self.followed.lock().unwrap();
            list.iter()
                .filter(|f| {
                    !f.told
                        && answering.iter().any(|a| match &a.origin {
                            Origin::Telegram { chat_id, message_id, .. } => {
                                *chat_id == f.context.chat_id && *message_id == Some(f.context.message_id)
                            }
                            Origin::Ppm => false,
                        })
                })
                .map(|f| f.id.clone())
                .collect()
        };
        for id in to_tell {
            self.tell_waiting_by_id(&id, session_id, waiting_for);
        }
    }

    pub fn answering(&self, session_id: Option<&str>) -> Vec<AnsweredReply> {
        self.tracker.answering(session_id)
    }

    pub fn on_card_created(&self, card: &CardCandidate) {
        self.tracker.on_card_created(card);
    }

    pub fn on_migrated(&self, old: &str, new: &str) {
        self.tracker.on_migrated(old, new);
    }

    pub fn clear(&self) {
        self.followed.lock().unwrap().clear();
        self.tracker.clear();
    }
}

static SINK: Mutex<Option<Arc<dyn TaskFollowupSink>>> = Mutex::new(None);
static TRACKER: OnceLock<TaskWordsFollowups> = OnceLock::new();
static LISTENERS: Mutex<Vec<tokio::task::JoinHandle<()>>> = Mutex::new(Vec::new());

pub fn attach_sink(sink: Arc<dyn TaskFollowupSink>) {
    *SINK.lock().unwrap() = Some(sink);
}

pub fn detach_sink(sink: Option<&Arc<dyn TaskFollowupSink>>) {
    let mut slot = SINK.lock().unwrap();
    if sink.is_none_or(|s| slot.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, s))) {
        *slot = None;
    }
}

pub fn tracker() -> Option<TaskWordsFollowups> {
    TRACKER.get().cloned()
}

pub fn answering(session_id: Option<&str>) -> Vec<AnsweredReply> {
    TRACKER.get().map(|t| t.answering(session_id)).unwrap_or_default()
}

struct LiveTaskWordsDeps(Server);

impl TaskWordsDeps for LiveTaskWordsDeps {
    fn canonical(&self, session_id: &str) -> String {
        crate::basic::sessions::live_id_for_server(&self.0, session_id)
    }
    fn is_idle(&self, session_id: &str) -> bool {
        !ports::get()
            .and_then(|p| p.control.live_state(session_id))
            .is_some_and(|l| l.running)
    }
    fn turn_id(&self, session_id: &str) -> Option<String> {
        ports::get()?.control.live_state(session_id)?.turn_id
    }
    fn now(&self) -> i64 {
        jiff::Timestamp::now().as_millisecond()
    }
    fn set_timer(&self, f: Box<dyn FnOnce() + Send>, ms: i64) -> Cancel {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return Box::new(|| {});
        };
        let task = handle.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(ms.max(0) as u64)).await;
            f();
        });
        Box::new(move || task.abort())
    }
    fn sink(&self) -> Option<Arc<dyn TaskFollowupSink>> {
        SINK.lock().unwrap().clone()
    }
    fn card_showing(&self, session_id: &str) -> Option<TaskWaitingFor> {
        let card = self.0.chats.live_card(session_id)?;
        Some(if card_store::truthy(&card["isQuestion"]) {
            TaskWaitingFor::Question
        } else {
            TaskWaitingFor::Approval
        })
    }
    fn scrub(&self, text: &str) -> String {
        self.0.vault.scrubber.scrub(text, None)
    }
}

/// What a chat waits on once an approval card is shown in it, or `None` when the card holds nothing: a deferred
/// script schedule offered off PPM lets the chat go on, so the chat is not waiting on it.
pub(crate) fn shown_card_waits_on(request_id: &str, card: &serde_json::Value) -> Option<TaskWaitingFor> {
    if crate::collab::deferred::is_deferred_id(request_id) {
        return None;
    }
    Some(if card_store::truthy(&card["isQuestion"]) {
        TaskWaitingFor::Question
    } else {
        TaskWaitingFor::Approval
    })
}

#[cfg(test)]
#[path = "task_words_followup_tests.rs"]
mod tests;

pub fn start(s: Server) {
    let tracker = TRACKER
        .get_or_init(|| TaskWordsFollowups::new(Arc::new(LiveTaskWordsDeps(s.clone()))))
        .clone();
    stop();
    let mut listeners = LISTENERS.lock().unwrap();
    if let Some(p) = ports::get() {
        let (tracker, mut rx) = (tracker.clone(), p.lifecycle.subscribe());
        listeners.push(tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(Lifecycle::Stream { session_id, event }) => tracker.on_stream(&session_id, &event),
                    Ok(Lifecycle::TurnEnded {
                        session_id,
                        outcome,
                        error,
                        cancelled_by,
                        turn_still_running,
                        stop,
                        ..
                    }) => {
                        let stop_msg = stop
                            .as_ref()
                            .and_then(|v| v["message"].as_str())
                            .map(str::to_owned);
                        let err = if cancelled_by.as_deref().is_some_and(|c| !c.is_empty()) {
                            None
                        } else {
                            error.filter(|e| !e.is_empty()).or(stop_msg)
                        };
                        tracker.on_turn_ended(
                            &session_id,
                            TurnEnd {
                                outcome: Some(followup_outcome(&outcome, &cancelled_by)),
                                turn_still_running,
                                error: err,
                            },
                        );
                    }
                    Ok(Lifecycle::Migrated { old_session_id, new_session_id }) => {
                        tracker.on_migrated(&old_session_id, &new_session_id);
                    }
                    Ok(Lifecycle::ApprovalShown { session_id, request_id, card }) => {
                        if let Some(waiting) = shown_card_waits_on(&request_id, &card) {
                            tracker.on_card_shown(&session_id, waiting);
                        }
                    }
                    // A deferred card (`review_in_ppm`) holds nothing: the chat goes on, so it is not waiting on it.
                    Ok(Lifecycle::PpmOnlyCardShown { session_id, kind, .. }) if kind != "review_in_ppm" => {
                        tracker.on_card_shown(&session_id, TaskWaitingFor::Ppm);
                    }
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                }
            }
        }));
    }
    let mut cards = card_store::changes().subscribe();
    listeners.push(tokio::spawn(async move {
        loop {
            match cards.recv().await {
                Ok(change) if change.change == "created" => {
                    tracker.on_card_created(&CardCandidate::from_card(&change.card))
                }
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            }
        }
    }));
}

pub fn ensure_started(s: Server) {
    if LISTENERS.lock().unwrap().iter().all(|h| h.is_finished()) {
        start(s);
    }
}

pub fn stop() {
    for handle in LISTENERS.lock().unwrap().drain(..) {
        handle.abort();
    }
    if let Some(t) = TRACKER.get() {
        t.clear();
    }
}
