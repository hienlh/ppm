//! The next-message suggestion on Telegram (`assistant-telegram-suggestion-button.ts`): one button under the last page
//! of the Assistant's answer, in every Telegram chat that answer went to. Pressing it sends the suggestion as the
//! user's next message (`press_suggestion` in `inbound.rs`).
//!
//! The suggestion service (`crate::suggestions`) offers a suggestion only after a turn a person typed ended cleanly,
//! and withdraws it ("cleared") the moment anything newer happens in the chat. Its answer and the answer's last page
//! race: the page is sent through the chat's send lane after the turn ends, and the suggestion can come before or
//! after that. So each ended turn is remembered with the turn id it ended on and, per chat, the message its last page
//! went out in once known; a suggestion is put on a page only when both name the same turn. A suggestion withdrawn
//! before its page is sent is never attached at all.
//!
//! The next-step box (`crate::next_step`, ppm/155) rides the same page: when the turn has one, its reply buttons replace
//! the suggestion's, one row, the recommendation first; pressing one sends its label (`Action::NextStep`). The box is
//! shown and withdrawn under the same turn rules, so both share the page bookkeeping here.
//!
//! Only the Assistant session a chat is bound to gets a button: the mirror reports only its own renderers, which
//! exist only for bound chats. Editing a message's buttons makes no sound, so quiet hours do not apply.
use super::{
    buttons::Codes,
    inbound::Action,
    send_queue::SendQueue,
    suggestion_parts::{markup_task, suggestion_fits_label, suggestion_label, SuggestionPress},
};
use crate::next_step::service::{News as NextNews, Service as NextService, Shown as NextShown};
use crate::suggestions::service::{News, Service, Shown};
use serde_json::json;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
};
use tokio::sync::broadcast;

/// Sessions kept before those with no button on the phone are dropped.
const MAX_SESSIONS: usize = 500;

/// The suggestion service as the Telegram side uses it.
pub(crate) trait Source: Send + Sync {
    fn subscribe(&self) -> broadcast::Receiver<News>;
    fn current(&self, session_id: &str) -> Option<Shown>;
    fn feedback(&self, id: &str, used: bool);
}

impl Source for Service {
    fn subscribe(&self) -> broadcast::Receiver<News> {
        Service::subscribe(self)
    }
    fn current(&self, session_id: &str) -> Option<Shown> {
        Service::current(self, session_id)
    }
    fn feedback(&self, id: &str, used: bool) {
        Service::feedback(self, id, used)
    }
}

/// The next-step service as the Telegram side uses it.
pub(crate) trait NextSource: Send + Sync {
    fn subscribe(&self) -> broadcast::Receiver<NextNews>;
    fn current(&self, session_id: &str) -> Option<NextShown>;
}

impl NextSource for NextService {
    fn subscribe(&self) -> broadcast::Receiver<NextNews> {
        NextService::subscribe(self)
    }
    fn current(&self, session_id: &str) -> Option<NextShown> {
        NextService::current(self, session_id)
    }
}

#[cfg(test)]
pub(crate) static TEST_SOURCE: Mutex<Option<Arc<dyn Source>>> = Mutex::new(None);
#[cfg(test)]
pub(crate) static TEST_NEXT_SOURCE: Mutex<Option<Arc<dyn NextSource>>> = Mutex::new(None);

/// The running next-step service, or `None` before the server started it.
pub(crate) fn live_next_source() -> Option<Arc<dyn NextSource>> {
    #[cfg(test)]
    if let Some(s) = TEST_NEXT_SOURCE.lock().unwrap().clone() {
        return Some(s);
    }
    crate::next_step::live::service().map(|s| s as Arc<dyn NextSource>)
}

/// The running suggestion service, or `None` before the server started it.
pub(crate) fn live_source() -> Option<Arc<dyn Source>> {
    #[cfg(test)]
    if let Some(s) = TEST_SOURCE.lock().unwrap().clone() {
        return Some(s);
    }
    crate::suggestions::live::service().map(|s| s as Arc<dyn Source>)
}

pub(crate) struct Deps {
    pub queue: SendQueue,
    pub codes: Arc<Codes<Action>>,
    /// The running service, asked again until there is one.
    pub source: Arc<dyn Fn() -> Option<Arc<dyn Source>> + Send + Sync>,
    /// Suggestions are on and so is their Telegram button.
    pub on: Arc<dyn Fn() -> bool + Send + Sync>,
    /// The turn id a session's latest turn opened.
    pub turn_id_of: Arc<dyn Fn(&str) -> Option<String> + Send + Sync>,
    /// The running next-step service, asked again until there is one.
    pub next_source: Arc<dyn Fn() -> Option<Arc<dyn NextSource>> + Send + Sync>,
    /// Whether a box from this source (`tool` or `fallback`) gets its buttons on Telegram.
    pub next_on: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

/// One ended turn's answer in one chat: the renderer that wrote it, and its last page once sent.
#[derive(Clone)]
struct AnswerPage {
    renderer: String,
    message_id: Option<i64>,
}

struct Answer {
    turn_id: Option<String>,
    chats: HashMap<String, AnswerPage>,
}

#[derive(Default)]
struct SessionState {
    /// The latest ended turn this mirror wrote an answer for.
    answer: Option<Answer>,
    /// The suggestion shown for the chat, until withdrawn.
    suggestion: Option<Shown>,
    /// The next-step box shown for the chat, until withdrawn; its buttons win over the suggestion's.
    next_step: Option<NextShown>,
    /// Chats a button row is on: chat id → the page it is on, and the id of the suggestion or box it offers.
    attached: HashMap<String, (AnswerPage, String)>,
}

pub(crate) struct SuggestionButtons {
    deps: Deps,
    sessions: Mutex<HashMap<String, SessionState>>,
    listener: Mutex<Option<tokio::task::JoinHandle<()>>>,
    next_listener: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl SuggestionButtons {
    pub(crate) fn new(deps: Deps) -> Arc<Self> {
        Arc::new(Self { deps, sessions: Mutex::default(), listener: Mutex::default(), next_listener: Mutex::default() })
    }

    /// The live wiring: the running service, the stored settings and the chat's live turn id.
    pub(crate) fn live(s: &crate::Server, queue: SendQueue, codes: Arc<Codes<Action>>) -> Arc<Self> {
        let s = s.clone();
        let s2 = s.clone();
        Self::new(Deps {
            queue,
            codes,
            source: Arc::new(live_source),
            on: Arc::new(move || {
                // A blocking SQLite read: on a multi-thread runtime, let tokio move this worker's other tasks away first.
                let read = || crate::suggestions::live::settings_now(&s).is_some_and(|x| x.enabled && x.telegram);
                match tokio::runtime::Handle::try_current().map(|h| h.runtime_flavor()) {
                    Ok(tokio::runtime::RuntimeFlavor::MultiThread) => tokio::task::block_in_place(read),
                    _ => read(),
                }
            }),
            turn_id_of: Arc::new(|session_id| super::ports::get()?.control.live_state(session_id)?.turn_id),
            next_source: Arc::new(live_next_source),
            next_on: Arc::new({
                let s = s2;
                move |source: &str| {
                    let read = || crate::next_step::live::telegram_on(&s, source);
                    match tokio::runtime::Handle::try_current().map(|h| h.runtime_flavor()) {
                        Ok(tokio::runtime::RuntimeFlavor::MultiThread) => tokio::task::block_in_place(read),
                        _ => read(),
                    }
                }
            }),
        })
    }

    /// Listens to the suggestion and next-step services if they are running yet; called again until they are.
    pub(crate) fn subscribe(self: &Arc<Self>) {
        self.subscribe_next();
        let mut slot = self.listener.lock().unwrap();
        if slot.as_ref().is_some_and(|h| !h.is_finished()) {
            return;
        }
        let Some(source) = (self.deps.source)() else { return };
        let mut rx = source.subscribe();
        let me: Weak<Self> = Arc::downgrade(self);
        *slot = Some(tokio::spawn(async move {
            loop {
                let news = match rx.recv().await {
                    Ok(n) => n,
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        log_info!("telegram", "suggestion buttons missed {n} suggestion events");
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => return,
                };
                let Some(me) = me.upgrade() else { return };
                me.on_news(news);
            }
        }));
    }

    fn subscribe_next(self: &Arc<Self>) {
        let mut slot = self.next_listener.lock().unwrap();
        if slot.as_ref().is_some_and(|h| !h.is_finished()) {
            return;
        }
        let Some(source) = (self.deps.next_source)() else { return };
        let mut rx = source.subscribe();
        let me: Weak<Self> = Arc::downgrade(self);
        *slot = Some(tokio::spawn(async move {
            loop {
                let news = match rx.recv().await {
                    Ok(n) => n,
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        log_info!("telegram", "next-step buttons missed {n} events");
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => return,
                };
                let Some(me) = me.upgrade() else { return };
                match news {
                    NextNews::Shown(b) => me.next_shown(b),
                    NextNews::Cleared { session_id, id } => me.next_cleared(&session_id, &id),
                }
            }
        }));
    }

    fn next_shown(&self, b: NextShown) {
        if !(self.deps.next_on)(b.source) {
            return;
        }
        let session_id = b.session_id.clone();
        state_of(&mut self.sessions.lock().unwrap(), &session_id).next_step = Some(b);
        self.attach_waiting(&session_id);
    }

    fn next_cleared(&self, session_id: &str, id: &str) {
        let mut sessions = self.sessions.lock().unwrap();
        let Some(state) = sessions.get_mut(session_id) else { return };
        if state.next_step.as_ref().is_some_and(|b| b.id == id) {
            state.next_step = None;
            self.sync(session_id, state);
        }
    }

    /// Stops putting buttons in a chat; its lane is emptied by the caller.
    pub(crate) fn forget_chat(&self, chat_id: &str) {
        for s in self.sessions.lock().unwrap().values_mut() {
            if let Some(a) = s.answer.as_mut() {
                a.chats.remove(chat_id);
            }
            s.attached.remove(chat_id);
        }
    }

    /// A turn ended and its answer is being finished in these chats, by these renderers (chat id, renderer key).
    /// Called by the mirror before it finishes them, so a fast last page always finds its turn.
    pub(crate) fn turn_ended(self: &Arc<Self>, session_id: &str, renderers: &[(String, String)]) {
        self.subscribe();
        let turn_id = (self.deps.turn_id_of)(session_id);
        let known = {
            let mut sessions = self.sessions.lock().unwrap();
            // Every chat in PPM ends turns; one never shown on Telegram needs no entry.
            if renderers.is_empty() && !sessions.contains_key(session_id) {
                return;
            }
            let state = state_of(&mut sessions, session_id);
            let chats = renderers
                .iter()
                .map(|(chat, renderer)| (chat.clone(), AnswerPage { renderer: renderer.clone(), message_id: None }))
                .collect();
            state.answer = Some(Answer { turn_id, chats });
            state.suggestion.as_ref().map(|s| s.id.clone())
        };
        // A suggestion that came before this turn end (Claude's own can) or before the listener was there.
        let current = (self.deps.source)().and_then(|src| src.current(session_id));
        let next = (self.deps.next_source)().and_then(|src| src.current(session_id));
        if let Some(b) = next.filter(|b| (self.deps.next_on)(b.source)) {
            state_of(&mut self.sessions.lock().unwrap(), session_id).next_step = Some(b);
        }
        match current {
            Some(c) if Some(&c.id) != known.as_ref() => self.suggested(c),
            _ => self.attach_waiting(session_id),
        }
    }

    /// A renderer's final answer is on the phone; `message_id` holds its last page.
    pub(crate) fn page_sent(&self, chat_id: &str, renderer: &str, message_id: i64) {
        let found = {
            let mut sessions = self.sessions.lock().unwrap();
            sessions.iter_mut().find_map(|(session_id, state)| {
                let page = state.answer.as_mut()?.chats.get_mut(chat_id).filter(|p| p.renderer == renderer)?;
                page.message_id = Some(message_id);
                Some(session_id.clone())
            })
        };
        if let Some(session_id) = found {
            self.attach_waiting(&session_id);
        }
    }

    pub(crate) fn renamed(&self, old_id: &str, new_id: &str) {
        let mut sessions = self.sessions.lock().unwrap();
        if let Some(state) = sessions.remove(old_id) {
            sessions.insert(new_id.to_owned(), state);
        }
    }

    fn on_news(&self, news: News) {
        match news {
            News::Suggested(s) => self.suggested(s),
            News::Cleared { session_id, id } => self.cleared(&session_id, &id),
        }
    }

    fn suggested(&self, s: Shown) {
        if !(self.deps.on)() {
            return;
        }
        // A press sends the whole suggestion, so the label must show all of it: one too long for a button gets no button
        // rather than one that sends words nobody saw.
        if !suggestion_fits_label(&s.text) {
            return;
        }
        let session_id = s.session_id.clone();
        // Offering a new one replaces the old on every page it is on.
        state_of(&mut self.sessions.lock().unwrap(), &session_id).suggestion = Some(s);
        self.attach_waiting(&session_id);
    }

    fn cleared(&self, session_id: &str, id: &str) {
        let mut sessions = self.sessions.lock().unwrap();
        let Some(state) = sessions.get_mut(session_id) else { return };
        if state.suggestion.as_ref().is_some_and(|s| s.id == id) {
            state.suggestion = None;
            self.sync(session_id, state);
        }
    }

    /// Puts the buttons on every page of the turn that is sent and does not show them yet.
    fn attach_waiting(&self, session_id: &str) {
        let mut sessions = self.sessions.lock().unwrap();
        if let Some(state) = sessions.get_mut(session_id) {
            self.sync(session_id, state);
        }
    }

    /// What the answer's pages should offer now: the box's replies, else the suggestion, each only for its own turn.
    /// Both name a turn and they differ: the answer is another turn's (Claude's own suggestion can arrive before its
    /// turn end reached the mirror), so the buttons wait for the right one.
    fn wanted(session_id: &str, state: &SessionState) -> Option<(String, Vec<(String, Action)>)> {
        let answer_turn = state.answer.as_ref()?.turn_id.as_deref();
        let same_turn = |t: Option<&str>| !matches!((t, answer_turn), (Some(a), Some(b)) if a != b);
        if let Some(b) = state.next_step.as_ref().filter(|b| same_turn(b.turn_id.as_deref())) {
            let buttons = b
                .step
                .replies
                .iter()
                .map(|label| {
                    let press = SuggestionPress { session_id: session_id.to_owned(), suggestion_id: b.id.clone(), turn_id: b.turn_id.clone(), text: label.clone() };
                    (suggestion_label(label), Action::NextStep(press))
                })
                .collect();
            return Some((b.id.clone(), buttons));
        }
        let s = state.suggestion.as_ref().filter(|s| same_turn(s.turn_id.as_deref()))?;
        let press = SuggestionPress { session_id: session_id.to_owned(), suggestion_id: s.id.clone(), turn_id: s.turn_id.clone(), text: s.text.clone() };
        Some((s.id.clone(), vec![(suggestion_label(&s.text), Action::Suggestion(press))]))
    }

    /// Brings every sent page of the turn in line with [`Self::wanted`]: buttons put on, replaced or taken off.
    fn sync(&self, session_id: &str, state: &mut SessionState) {
        let wanted = Self::wanted(session_id, state);
        // Pages showing something no longer wanted lose it (or get what is wanted instead, below).
        let stale: Vec<String> = state
            .attached
            .iter()
            .filter(|(_, (_, id))| wanted.as_ref().is_none_or(|(w, _)| w != id))
            .map(|(chat, _)| chat.clone())
            .collect();
        for chat_id in stale {
            let (page, _) = state.attached.remove(&chat_id).unwrap();
            let still_on_answer = state.answer.as_ref().and_then(|a| a.chats.get(&chat_id)).is_some_and(|p| p.message_id == page.message_id);
            if let (Some(message_id), false) = (page.message_id, wanted.is_some() && still_on_answer) {
                // The codes stay (until pressed, or a day): a press racing the removal is then told the suggestion is
                // out of date, rather than that the button means nothing.
                self.deps.queue.enqueue(&chat_id, markup_task(&chat_id, message_id, None, "remove suggestion button", true));
            }
        }
        let (Some((id, buttons)), Some(answer)) = (wanted, state.answer.as_ref()) else { return };
        let mut attach = Vec::new();
        for (chat_id, page) in &answer.chats {
            let Some(message_id) = page.message_id else { continue };
            if state.attached.contains_key(chat_id) {
                continue;
            }
            let row: Vec<_> = buttons
                .iter()
                .map(|(label, action)| json!({"text": label, "callback_data": self.deps.codes.mint(chat_id, &group_of(&id, chat_id), action.clone())}))
                .collect();
            attach.push((chat_id.clone(), page.clone(), message_id, json!({"inline_keyboard": [row]})));
        }
        for (chat_id, page, message_id, markup) in attach {
            state.attached.insert(chat_id.clone(), (page, id.clone()));
            self.deps.queue.enqueue(&chat_id, markup_task(&chat_id, message_id, Some(markup), "suggestion button", false));
        }
    }

    #[cfg(test)]
    pub(crate) fn sessions_len(&self) -> usize {
        self.sessions.lock().unwrap().len()
    }
}

fn state_of<'a>(sessions: &'a mut HashMap<String, SessionState>, session_id: &str) -> &'a mut SessionState {
    if !sessions.contains_key(session_id) && sessions.len() > MAX_SESSIONS {
        // Sessions come and go; a long-running server must not keep one entry per chat ever seen.
        sessions.retain(|_, s| !s.attached.is_empty());
    }
    sessions.entry(session_id.to_owned()).or_default()
}

/// One suggestion's codes in one chat: spent together (a press, a withdrawal).
fn group_of(suggestion_id: &str, chat_id: &str) -> String {
    format!("suggestion:{suggestion_id}:{chat_id}")
}
