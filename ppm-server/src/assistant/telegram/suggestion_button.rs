//! The next-message suggestion on Telegram (TS `assistant-telegram-suggestion-button.ts`): one button under the last page
//! of the Assistant's answer, in every Telegram chat that answer went to. Pressing it sends the suggestion as the user's
//! next message (`Inbound::press_suggestion`).
//!
//! The suggestion service offers a suggestion only after a turn a person typed ended cleanly, and withdraws it the moment
//! anything newer happens in the chat. Its answer and the answer's last page race: the page is sent through the chat's
//! send lane after the turn ends, and the suggestion can come before or after that. So each ended turn is remembered with
//! the turn id it ended on and, per chat, the message its last page went out in once known; a suggestion is put on a page
//! only when both name the same turn. A suggestion withdrawn before its page is sent is never attached at all.
//!
//! The next-step box (`crate::next_step`, ppm/155) shows on the same page: while it is up for the answer's turn its
//! replies replace the suggestion's button, one button each, and a press sends the label as the user's message
//! (`Inbound::press_suggestion` with `next_step`).
//!
//! Only the Assistant session a chat is bound to gets a button: the mirror reports only its own renderers, which exist only
//! for bound, connected chats. Editing a message's buttons makes no sound, so quiet hours do not apply.
use super::{
    buttons::Codes,
    inbound::Action,
    send_queue::SendQueue,
    suggestion_parts::{markup_task, suggestion_fits_label, suggestion_label, SuggestionPress},
    turn_renderer::Renderer,
};
use crate::next_step::service::{News as NextNews, Shown as NextShown};
use crate::suggestions::{service::Listener, News, Shown};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Sessions kept before the ones with no button on a phone are dropped.
const MAX_SESSIONS: usize = 500;

/// One ended turn's answer in one chat: the renderer that wrote it, and its last page once sent.
#[derive(Clone)]
struct AnswerPage {
    renderer: Renderer,
    message_id: Option<i64>,
    base_rows: Vec<Value>,
}

#[derive(Default)]
struct SessionState {
    /// The latest ended turn this mirror wrote an answer for: its turn id and its page per chat.
    answer: Option<(Option<String>, HashMap<String, AnswerPage>)>,
    /// The suggestion shown for the chat, until withdrawn.
    suggestion: Option<Shown>,
    /// The next-step box shown for the chat, until withdrawn; its replies win over the suggestion's button.
    next_step: Option<NextShown>,
    /// Chats a button row is on: chat id → the page it is on, and the id of the suggestion or box it offers.
    attached: HashMap<String, (AnswerPage, String)>,
}

/// What the buttons read of the suggestion service and the chats.
pub struct ButtonDeps {
    pub queue: SendQueue,
    pub codes: Arc<Codes<Action>>,
    /// The suggestion shown for a chat now.
    pub current: Arc<dyn Fn(&str) -> Option<Shown> + Send + Sync>,
    /// (`enabled`, `telegram`) of the settings.
    pub settings: Arc<dyn Fn() -> (bool, bool) + Send + Sync>,
    /// The turn id a session's latest turn opened.
    pub turn_id_of: Arc<dyn Fn(&str) -> Option<String> + Send + Sync>,
    /// Listens to the service if it is running yet: the id to stop with.
    pub subscribe: Arc<dyn Fn(Listener) -> Option<u64> + Send + Sync>,
    pub unsubscribe: Arc<dyn Fn(u64) + Send + Sync>,
    /// The next-step box shown for a chat now (`next_step::live`).
    pub next_current: Arc<dyn Fn(&str) -> Option<NextShown> + Send + Sync>,
    /// The next-step service's news, once it runs.
    pub next_subscribe: Arc<dyn Fn() -> Option<tokio::sync::broadcast::Receiver<NextNews>> + Send + Sync>,
    /// Whether a box from this source (`tool` or `fallback`) gets its buttons: its own switch.
    pub next_on: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

struct Inner {
    deps: ButtonDeps,
    sessions: Mutex<HashMap<String, SessionState>>,
    listening: Mutex<Option<u64>>,
    next_listening: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

#[derive(Clone)]
pub struct SuggestionButtons(Arc<Inner>);

/// One suggestion's codes in one chat: spent together (a press, a withdrawal).
fn group_of(suggestion_id: &str, chat_id: &str) -> String {
    format!("suggestion:{suggestion_id}:{chat_id}")
}

impl SuggestionButtons {
    pub fn new(deps: ButtonDeps) -> Self {
        Self(Arc::new(Inner { deps, sessions: Mutex::default(), listening: Mutex::default(), next_listening: Mutex::default() }))
    }

    /// Listens to the suggestion service if it is running yet; called again until it is.
    pub fn subscribe(&self) {
        self.subscribe_next();
        let mut listening = self.0.listening.lock().unwrap();
        if listening.is_some() {
            return;
        }
        let weak = Arc::downgrade(&self.0);
        *listening = (self.0.deps.subscribe)(Arc::new(move |news: &News| {
            if let Some(inner) = weak.upgrade() {
                SuggestionButtons(inner).on_news(news);
            }
        }));
    }

    /// Listens to the next-step service if it runs yet (and there is a runtime to listen on); called again until it does.
    fn subscribe_next(&self) {
        let mut slot = self.0.next_listening.lock().unwrap();
        if slot.as_ref().is_some_and(|h| !h.is_finished()) {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else { return };
        let Some(mut rx) = (self.0.deps.next_subscribe)() else { return };
        let weak = Arc::downgrade(&self.0);
        *slot = Some(handle.spawn(async move {
            loop {
                let news = match rx.recv().await {
                    Ok(news) => news,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        log_info!("telegram", "next-step buttons missed {n} events");
                        continue;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                };
                let Some(inner) = weak.upgrade() else { return };
                let me = SuggestionButtons(inner);
                match news {
                    NextNews::Shown(b) => me.next_shown(b),
                    NextNews::Cleared { session_id, id } => me.next_cleared(&session_id, &id),
                }
            }
        }));
    }

    fn next_shown(&self, b: NextShown) {
        if !(self.0.deps.next_on)(b.source) {
            return;
        }
        let mut sessions = self.0.sessions.lock().unwrap();
        let sid = b.session_id.clone();
        let state = self.state(&mut sessions, &sid);
        state.next_step = Some(b);
        self.sync(&sid, state);
    }

    fn next_cleared(&self, session_id: &str, id: &str) {
        let mut sessions = self.0.sessions.lock().unwrap();
        if let Some(state) = sessions.get_mut(session_id).filter(|s| s.next_step.as_ref().is_some_and(|b| b.id == id)) {
            state.next_step = None;
            self.sync(session_id, state);
        }
    }

    pub fn detach(&self) {
        if let Some(id) = self.0.listening.lock().unwrap().take() {
            (self.0.deps.unsubscribe)(id);
        }
        if let Some(h) = self.0.next_listening.lock().unwrap().take() {
            h.abort();
        }
        self.0.sessions.lock().unwrap().clear();
    }

    /// Stops putting buttons in a chat; its lane is emptied by the caller.
    pub fn forget_chat(&self, chat_id: &str) {
        for s in self.0.sessions.lock().unwrap().values_mut() {
            if let Some((_, chats)) = s.answer.as_mut() {
                chats.remove(chat_id);
            }
            s.attached.remove(chat_id);
        }
    }

    /// A turn ended and its answer is being finished in these chats, by these renderers. Called by the mirror before it
    /// finishes them, so a fast last page always finds its turn.
    pub fn turn_ended(&self, session_id: &str, renderers: &[(String, Renderer)]) {
        self.subscribe();
        let turn_id = (self.0.deps.turn_id_of)(session_id);
        // A suggestion that came before this turn end (Claude's own can) or before the listener was there.
        let current = (self.0.deps.current)(session_id);
        // So can a box the AI asked for in this turn: it is shown at the turn end, which may reach the service first.
        let next = (self.0.deps.next_current)(session_id).filter(|b| (self.0.deps.next_on)(b.source));
        let mut sessions = self.0.sessions.lock().unwrap();
        // Every chat in PPM ends turns; one never shown on Telegram needs no entry.
        if renderers.is_empty() && !sessions.contains_key(session_id) {
            return;
        }
        let state = self.state(&mut sessions, session_id);
        let chats = renderers.iter().map(|(chat, r)| (chat.clone(), AnswerPage { renderer: r.clone(), message_id: None, base_rows: Vec::new() })).collect();
        state.answer = Some((turn_id, chats));
        if next.is_some() {
            state.next_step = next;
        }
        match current {
            Some(s) if state.suggestion.as_ref().map(|x| &x.id) != Some(&s.id) => {
                drop(sessions);
                self.suggested(s);
            }
            _ => self.attach_waiting(session_id, state),
        }
    }

    /// A renderer's final answer is on the phone; `message_id` holds its last page.
    pub fn page_sent(&self, chat_id: &str, renderer: &Renderer, message_id: i64) {
        let mut sessions = self.0.sessions.lock().unwrap();
        let found = sessions.iter_mut().find_map(|(sid, state)| {
            let page = state.answer.as_mut()?.1.get_mut(chat_id).filter(|p| p.renderer.same(renderer))?;
            page.message_id = Some(message_id);
            Some(sid.clone())
        });
        if let Some(sid) = found {
            let state = sessions.get_mut(&sid).unwrap();
            self.attach_waiting(&sid, state);
        }
    }

    pub fn renamed(&self, old_id: &str, new_id: &str) {
        let mut sessions = self.0.sessions.lock().unwrap();
        if let Some(state) = sessions.remove(old_id) {
            sessions.insert(new_id.to_owned(), state);
        }
    }

    fn on_news(&self, news: &News) {
        match news {
            News::Suggested(s) => self.suggested(s.clone()),
            News::Cleared { session_id, id } => {
                let mut sessions = self.0.sessions.lock().unwrap();
                if let Some(state) = sessions.get_mut(session_id).filter(|s| s.suggestion.as_ref().is_some_and(|x| &x.id == id)) {
                    state.suggestion = None;
                    self.sync(session_id, state);
                }
            }
        }
    }

    fn suggested(&self, s: Shown) {
        let (enabled, telegram) = (self.0.deps.settings)();
        if !(enabled && telegram) {
            return;
        }
        // A press sends the whole suggestion, so the label must show all of it: one too long for a button gets no button
        // rather than one that sends words nobody saw.
        if !suggestion_fits_label(&s.text) {
            return;
        }
        let mut sessions = self.0.sessions.lock().unwrap();
        let sid = s.session_id.clone();
        let state = self.state(&mut sessions, &sid);
        // A new one replaces the old: the pages showing the old one get the new one (`sync`).
        state.suggestion = Some(s);
        self.sync(&sid, state);
    }

    fn attach_waiting(&self, session_id: &str, state: &mut SessionState) {
        self.sync(session_id, state);
    }

    /// What the answer's pages should offer now: the box's replies, else the suggestion, each only for its own turn. Both
    /// name a turn and they differ: the answer is another turn's (Claude's own suggestion can arrive before its turn end
    /// reached the mirror), so the buttons wait for the right one.
    fn wanted(session_id: &str, state: &SessionState) -> Option<(String, Vec<(String, Action)>)> {
        let answer_turn = state.answer.as_ref()?.0.as_deref();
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

    /// Brings every sent page of the turn in line with [`Self::wanted`]: a row put on, replaced or taken off, the page's
    /// other buttons kept.
    fn sync(&self, session_id: &str, state: &mut SessionState) {
        let wanted = Self::wanted(session_id, state);
        // Pages showing something no longer wanted lose it, or get what is wanted instead (below).
        let stale: Vec<String> = state
            .attached
            .iter()
            .filter(|(_, (_, id))| wanted.as_ref().is_none_or(|(w, _)| w != id))
            .map(|(chat, _)| chat.clone())
            .collect();
        for chat_id in stale {
            let (page, _) = state.attached.remove(&chat_id).unwrap();
            let still_on_answer = state.answer.as_ref().and_then(|(_, chats)| chats.get(&chat_id)).is_some_and(|p| p.message_id == page.message_id);
            if let (Some(message_id), false) = (page.message_id, wanted.is_some() && still_on_answer) {
                // The codes stay (until pressed, or a day): a press racing the removal is then told the suggestion is
                // out of date, rather than that the button means nothing.
                let rest = (!page.base_rows.is_empty()).then(|| json!({"inline_keyboard": page.base_rows}));
                self.0.deps.queue.enqueue(&chat_id, markup_task(&chat_id, message_id, rest, "remove suggestion button", true));
            }
        }
        let (Some((id, buttons)), Some((_, chats))) = (wanted, state.answer.as_ref()) else { return };
        let mut attach = Vec::new();
        for (chat_id, page) in chats {
            let Some(message_id) = page.message_id else { continue };
            if state.attached.contains_key(chat_id) {
                continue;
            }
            let row: Vec<Value> = buttons
                .iter()
                .map(|(label, action)| json!({"text": label, "callback_data": self.0.deps.codes.mint(chat_id, &group_of(&id, chat_id), action.clone())}))
                .collect();
            let mut rows = page.base_rows.clone();
            rows.push(Value::Array(row));
            attach.push((chat_id.clone(), page.clone(), message_id, json!({"inline_keyboard": rows})));
        }
        for (chat_id, page, message_id, markup) in attach {
            state.attached.insert(chat_id.clone(), (page, id.clone()));
            self.0.deps.queue.enqueue(&chat_id, markup_task(&chat_id, message_id, Some(markup), "suggestion button", false));
        }
    }

    fn state<'a>(&self, sessions: &'a mut HashMap<String, SessionState>, session_id: &str) -> &'a mut SessionState {
        if !sessions.contains_key(session_id) && sessions.len() > MAX_SESSIONS {
            // Sessions come and go; a long-running server must not keep one entry per chat ever seen.
            sessions.retain(|_, s| !s.attached.is_empty());
        }
        sessions.entry(session_id.to_owned()).or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        client::fake::*,
        send_queue::Options,
        state::{State, Store},
        turn_renderer::Deps,
    };
    use super::*;
    use crate::suggestions::service::Source;
    use std::time::Duration;

    struct Rig {
        fake: Arc<Fake>,
        queue: SendQueue,
        buttons: SuggestionButtons,
        current: Arc<Mutex<Option<Shown>>>,
        on: Arc<Mutex<(bool, bool)>>,
    }

    fn rig() -> Rig {
        let fake = Fake::new();
        let queue = SendQueue::new(Arc::new(unthrottled(&fake)), Options { can_send: Arc::new(|_| true), scale: |_| Duration::ZERO });
        let current: Arc<Mutex<Option<Shown>>> = Arc::default();
        let on = Arc::new(Mutex::new((true, true)));
        let (c, o) = (current.clone(), on.clone());
        let buttons = SuggestionButtons::new(ButtonDeps {
            queue: queue.clone(),
            codes: Arc::new(Codes::system_clock()),
            current: Arc::new(move |_| c.lock().unwrap().clone()),
            settings: Arc::new(move || *o.lock().unwrap()),
            turn_id_of: Arc::new(|_| Some("t1".into())),
            subscribe: Arc::new(|_| None),
            unsubscribe: Arc::new(|_| {}),
            next_current: Arc::new(|_| None),
            next_subscribe: Arc::new(|| None),
            next_on: Arc::new(|_| true),
        });
        Rig { fake, queue, buttons, current, on }
    }

    fn renderer(queue: &SendQueue) -> Renderer {
        Renderer::new(Deps {
            queue: queue.clone(),
            state: Store::new(State::default(), Arc::new(|_| {})),
            chat_id: "5".into(),
            origin: "telegram".into(),
            show_tool_calls: Arc::new(|| false),
            on_delivered: None,
            on_message: None,
            on_final: None,
            now_ms: Arc::new(|| 0),
            prime_paths: None,
            silent: None,
        })
    }

    fn shown(id: &str, text: &str, turn: Option<&str>) -> Shown {
        Shown { id: id.into(), session_id: "s1".into(), turn_id: turn.map(str::to_owned), text: text.into(), source: Source::OneShot, used: false }
    }

    fn markups(fake: &Fake) -> Vec<Value> {
        fake.sent("editMessageReplyMarkup")
    }

    #[tokio::test]
    async fn a_suggestion_goes_on_the_answer_s_last_page_once_both_are_in() {
        let r = rig();
        let answer = renderer(&r.queue);
        r.buttons.turn_ended("s1", &[("5".into(), answer.clone())]);
        r.buttons.on_news(&News::Suggested(shown("sg", "Run the parser tests now", Some("t1"))));
        r.queue.when_idle().await;
        assert!(markups(&r.fake).is_empty(), "no page yet: nothing to put it on");
        r.buttons.page_sent("5", &answer, 101);
        r.queue.when_idle().await;
        let set = markups(&r.fake);
        assert_eq!(set.len(), 1);
        assert_eq!(set[0]["message_id"], 101);
        assert_eq!(set[0]["reply_markup"]["inline_keyboard"][0][0]["text"], "Run the parser tests now");
        assert!(set[0]["reply_markup"]["inline_keyboard"][0][0]["callback_data"].as_str().unwrap().starts_with("a:"));
        // Withdrawn: the button goes.
        r.buttons.on_news(&News::Cleared { session_id: "s1".into(), id: "sg".into() });
        r.queue.when_idle().await;
        let set = markups(&r.fake);
        assert_eq!(set.len(), 2);
        assert_eq!(set[1]["reply_markup"], json!({"inline_keyboard": []}));
    }

    /// ppm/155: the next-step box's replies replace the suggestion's button on the answer, one button each, and when the
    /// box goes the suggestion comes back; a press is a `NextStep` action carrying the label.
    #[tokio::test]
    async fn the_next_step_box_s_replies_replace_the_suggestion_on_the_answer_and_go_with_it() {
        let r = rig();
        let answer = renderer(&r.queue);
        r.buttons.turn_ended("s1", &[("5".into(), answer.clone())]);
        r.buttons.on_news(&News::Suggested(shown("sg", "Run the parser tests now", Some("t1"))));
        r.buttons.page_sent("5", &answer, 101);
        r.queue.when_idle().await;
        let step = crate::next_step::Step { recap: "Fixed.".into(), ask: Some("Commit it?".into()), replies: vec!["Commit".into(), "Not yet".into()] };
        r.buttons.next_shown(NextShown { id: "ns-1".into(), session_id: "s1".into(), turn_id: Some("t1".into()), step, source: "tool" });
        r.queue.when_idle().await;
        let set = markups(&r.fake);
        assert_eq!(set.len(), 2);
        let row = &set[1]["reply_markup"]["inline_keyboard"][0];
        assert_eq!((row[0]["text"].as_str(), row[1]["text"].as_str()), (Some("Commit"), Some("Not yet")));
        match r.buttons.0.deps.codes.peek(row[0]["callback_data"].as_str(), "5") {
            super::super::buttons::Take::Ok { action: Action::NextStep(p), .. } => assert_eq!((p.text.as_str(), p.suggestion_id.as_str()), ("Commit", "ns-1")),
            _ => panic!("a box reply is a NextStep press"),
        }
        // The box goes: the suggestion is offered again.
        r.buttons.next_cleared("s1", "ns-1");
        r.queue.when_idle().await;
        let set = markups(&r.fake);
        assert_eq!(set.len(), 3);
        assert_eq!(set[2]["reply_markup"]["inline_keyboard"][0][0]["text"], "Run the parser tests now");
    }

    #[tokio::test]
    async fn a_suggestion_withdrawn_before_its_page_is_sent_is_never_attached() {
        let r = rig();
        let answer = renderer(&r.queue);
        r.buttons.turn_ended("s1", &[("5".into(), answer.clone())]);
        r.buttons.on_news(&News::Suggested(shown("sg", "Deploy to staging", Some("t1"))));
        r.buttons.on_news(&News::Cleared { session_id: "s1".into(), id: "sg".into() });
        r.buttons.page_sent("5", &answer, 101);
        r.queue.when_idle().await;
        assert!(markups(&r.fake).is_empty());
    }

    #[tokio::test]
    async fn a_suggestion_already_offered_at_the_turn_end_is_attached_and_another_turn_s_waits() {
        let r = rig();
        *r.current.lock().unwrap() = Some(shown("sg", "Commit this", Some("t1")));
        let answer = renderer(&r.queue);
        r.buttons.turn_ended("s1", &[("5".into(), answer.clone())]);
        r.buttons.page_sent("5", &answer, 101);
        r.queue.when_idle().await;
        assert_eq!(markups(&r.fake).len(), 1);
        // Another turn's suggestion does not go on this answer.
        let r = rig();
        let answer = renderer(&r.queue);
        r.buttons.turn_ended("s1", &[("5".into(), answer.clone())]);
        r.buttons.page_sent("5", &answer, 101);
        r.buttons.on_news(&News::Suggested(shown("sg", "Commit this", Some("t0"))));
        r.queue.when_idle().await;
        assert!(markups(&r.fake).is_empty());
    }

    #[tokio::test]
    async fn no_button_when_switched_off_or_too_long_for_its_label() {
        let r = rig();
        *r.on.lock().unwrap() = (true, false);
        let answer = renderer(&r.queue);
        r.buttons.turn_ended("s1", &[("5".into(), answer.clone())]);
        r.buttons.page_sent("5", &answer, 101);
        r.buttons.on_news(&News::Suggested(shown("sg", "Commit this", Some("t1"))));
        *r.on.lock().unwrap() = (true, true);
        r.buttons.on_news(&News::Suggested(shown("sg2", &"word ".repeat(20), Some("t1"))));
        r.queue.when_idle().await;
        assert!(markups(&r.fake).is_empty());
    }

    #[tokio::test]
    async fn a_chat_with_no_telegram_answer_keeps_no_entry() {
        let r = rig();
        r.buttons.turn_ended("s1", &[]);
        assert!(r.buttons.0.sessions.lock().unwrap().is_empty());
    }
}
