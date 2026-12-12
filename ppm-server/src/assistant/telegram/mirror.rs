//! Mirrors an Assistant session into the Telegram chats bound to it (`assistant-telegram.service.ts`, the part that
//! listens to the chat lifecycle): what is typed in PPM shows as one line, the answer streams into a draft that is
//! edited as text arrives, and the turn ends with its footer. It only consumes `ports::Lifecycle`; it makes no card
//! transitions. A session's approval and question cards (`ApprovalShown`/`ApprovalResolved`) are handed to `ApprovalCards`,
//! which shows them in every bound chat and answers them through `ChatControl::answer_approval`.
use super::{
    approval_cards::ApprovalCards,
    backend::Backend,
    cards_desk::CardsDesk,
    client::strip_html,
    own_answers::{note_answer_turn, record_answer_message, rename_answer_session, AnswerTurn},
    ports::{ChatControl, Lifecycle, Outcome as TurnOutcome},
    redact::redact_for_telegram,
    send_queue::{send_message_task, Message, SendQueue, SendTaskOptions},
    state::Store,
    suggestion_button::SuggestionButtons,
    turn_renderer::{Deps as RenderDeps, Renderer, WeakRenderer},
    wait_notes::{AssistantTelegramWaitNotes, WaitNotesDeps, WAIT_NOTE_AFTER_MS},
    wake_gate::{Held, WakeTurnGate, MANAGER_NEWS_LINE, WATCH_NEWS_LINE},
};
use crate::{assistant::wake::NEWS_OPENER, notifications::escape_html};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock, Weak},
};
use tokio::sync::broadcast;

/// How long the chats bound to a session are remembered; a stream event asks every few milliseconds.
const CHATS_TTL_MS: i64 = 2000;

/// Whether the user is at PPM, so mirrored lines and turns go out without a sound (`assistant-telegram-silence.ts`).
#[derive(Clone)]
pub struct Silence {
    /// The `quiet_while_in_ppm` switch is on.
    pub enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    /// The switch is on and the user typed in PPM or touched a PPM tab within the window.
    pub in_ppm: Arc<dyn Fn() -> bool + Send + Sync>,
}

/// Which messages of a turn go out without a sound, by who started it (`turnSilence` in `assistant-telegram-mirror.ts`).
pub fn turn_silence(origin: Option<&str>, silence: Option<&Silence>) -> Option<Arc<dyn Fn(&str) -> bool + Send + Sync>> {
    let s = silence?;
    if origin == Some("telegram") {
        return None;
    }
    if origin == Some("ws") {
        let (enabled, in_ppm) = (s.enabled.clone(), s.in_ppm.clone());
        return Some(Arc::new(move |phase| if phase == "draft" { enabled() } else { in_ppm() }));
    }
    let in_ppm = s.in_ppm.clone();
    Some(Arc::new(move |_| in_ppm()))
}

pub struct Mirror(Arc<Inner>);

struct Inner {
    backend: Arc<dyn Backend>,
    control: Arc<dyn ChatControl>,
    queue: SendQueue,
    store: Store,
    now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
    chats: Mutex<HashMap<String, (i64, Vec<String>)>>,
    /// One renderer per session and chat while a turn is being written.
    turns: Mutex<HashMap<(String, String), Renderer>>,
    /// The running turn of each session as its answer messages are recorded in `own_answers`.
    answer_turns: Mutex<HashMap<String, AnswerTurn>>,
    /// Holds wake turns until they say something other than `[no reply]`.
    wake_gate: Mutex<WakeTurnGate>,
    /// Draft-only wait lines while a turn sits in a `wait: true` session tool call.
    wait_notes: OnceLock<AssistantTelegramWaitNotes>,
    /// Whether the session's running turn has carried outside text (`assistant_provenance.is_untrusted`).
    turn_untrusted: Mutex<Option<Arc<dyn Fn(&str) -> bool + Send + Sync>>>,
    /// The approval and question cards; none until the bridge hands them over.
    approvals: Mutex<Option<ApprovalCards>>,
    /// The pinned card desk; database approval notices leave it when their approval resolves.
    desk: Mutex<Option<Arc<CardsDesk>>>,
    /// Primes absolute paths in final answers so `markdown_to_telegram_html` turns them into `/files?path=` links.
    prime_paths: Mutex<Option<Arc<dyn Fn(String) -> super::ports::BoxFut<()> + Send + Sync>>>,
    /// Whether the user is at PPM; none leaves every line and turn loud.
    silence: Mutex<Option<Silence>>,
    /// The next-message suggestion under each answer's last page; none until the bridge hands it over.
    suggestions: Mutex<Option<SuggestionButtons>>,
}

impl Mirror {
    pub fn new(
        backend: Arc<dyn Backend>,
        control: Arc<dyn ChatControl>,
        queue: SendQueue,
        store: Store,
        now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Self {
        let inner = Arc::new(Inner {
            backend,
            control,
            queue,
            store,
            now_ms,
            chats: Mutex::default(),
            turns: Mutex::default(),
            answer_turns: Mutex::default(),
            wake_gate: Mutex::default(),
            wait_notes: OnceLock::new(),
            turn_untrusted: Mutex::default(),
            approvals: Mutex::default(),
            desk: Mutex::default(),
            prime_paths: Mutex::default(),
            silence: Mutex::default(),
            suggestions: Mutex::default(),
        });
        let weak: Weak<Inner> = Arc::downgrade(&inner);
        let wait_notes = AssistantTelegramWaitNotes::new(WaitNotesDeps {
            renderers: Arc::new(move |session_id| {
                weak.upgrade().map(|i| i.live(session_id)).unwrap_or_default()
            }),
            describe_chat: None,
            after_ms: WAIT_NOTE_AFTER_MS,
            set_timer: None,
        });
        let _ = inner.wait_notes.set(wait_notes);
        Self(inner)
    }

    /// The cards the session's approvals and questions are shown on.
    pub fn set_approvals(&self, cards: ApprovalCards) {
        *self.0.approvals.lock().unwrap() = Some(cards);
    }

    /// The pinned card desk, so database notices (`db:<requestId>`) leave when their approval resolves.
    pub fn set_desk(&self, desk: Arc<CardsDesk>) {
        *self.0.desk.lock().unwrap() = Some(desk);
    }

    /// Path-link primer called before formatting each final answer.
    pub fn set_prime_paths(&self, prime: Arc<dyn Fn(String) -> super::ports::BoxFut<()> + Send + Sync>) {
        *self.0.prime_paths.lock().unwrap() = Some(prime);
    }

    /// The next-message suggestion's button under each answer; starts listening to the suggestion service.
    pub fn set_suggestions(&self, buttons: SuggestionButtons) {
        buttons.subscribe();
        *self.0.suggestions.lock().unwrap() = Some(buttons);
    }

    /// The bridge stops: the suggestion service is no longer listened to.
    pub fn detach(&self) {
        if let Some(buttons) = self.0.suggestions.lock().unwrap().take() {
            buttons.detach();
        }
    }

    /// Whether the user is at PPM, so mirrored lines and turns go out silently while they are.
    pub fn set_silence(&self, silence: Silence) {
        *self.0.silence.lock().unwrap() = Some(silence);
    }

    /// Checks whether a session's running turn carries outside text (`assistant_provenance.is_untrusted`).
    pub fn set_turn_untrusted(&self, f: Arc<dyn Fn(&str) -> bool + Send + Sync>) {
        *self.0.turn_untrusted.lock().unwrap() = Some(f);
    }

    /// Describes a target session for draft wait lines (`“Title” in project`).
    pub fn set_describe_chat(&self, f: Arc<dyn Fn(&str) -> Option<String> + Send + Sync>) {
        if let Some(wn) = self.0.wait_notes.get() {
            wn.set_describe_chat(f);
        }
    }

    /// Reads the bus until it closes or the task is aborted.
    pub fn spawn(&self, mut rx: broadcast::Receiver<Lifecycle>) -> tokio::task::JoinHandle<()> {
        let me = Mirror(self.0.clone());
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(event) => me.handle(event),
                    Err(broadcast::error::RecvError::Lagged(n)) => log_info!("telegram", "mirror missed {n} lifecycle events"),
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        })
    }

    /// Chats bound or unbound: the next event asks again.
    pub fn invalidate(&self) {
        self.0.chats.lock().unwrap().clear();
    }

    /// Whether a turn of this session is being written into some chat now.
    pub fn telling(&self, session_id: &str) -> bool {
        self.0.turns.lock().unwrap().iter().any(|((s, _), r)| s == session_id && !r.is_finished())
    }

    pub fn forget_chat(&self, chat_id: &str) {
        if let Some(cards) = self.0.approvals.lock().unwrap().as_ref() {
            cards.forget_chat(chat_id);
        }
        self.0.turns.lock().unwrap().retain(|(_, c), _| c != chat_id);
        self.0.chats.lock().unwrap().clear();
        if let Some(buttons) = self.0.suggestions.lock().unwrap().as_ref() {
            buttons.forget_chat(chat_id);
        }
    }

    pub fn handle(&self, event: Lifecycle) {
        let inner = &self.0;
        match event {
            Lifecycle::UserMessage { session_id, text, origin, image_count, .. } => {
                let chats = inner.chats_for(&session_id);
                if chats.is_empty() {
                    return;
                }
                // A turn PPM started waits until it has something to say (see WakeTurnGate).
                if origin == "watch" {
                    let line = if text.contains(NEWS_OPENER) {
                        MANAGER_NEWS_LINE
                    } else {
                        WATCH_NEWS_LINE
                    };
                    inner.wake_gate.lock().unwrap().hold(&session_id, Some(line.to_owned()));
                    return;
                }
                // Record the answer turn while provenance is live, even before the first stream chunk.
                let _ = inner.answer_turn(&session_id);
                inner.check_trust(&session_id);
                if origin != "ws" {
                    // A message from Telegram is already on the phone; schedules and sessions speak through their answer.
                    // The answer's draft ("…") opens now, as TS's `onUserMessage` does: the phone shows the Assistant at
                    // work while it thinks or runs tools, instead of nothing until its first words.
                    if origin != "watch" {
                        // A watch's wake turn stays silent until it has news (WakeTurnGate), so it opens no draft.
                        inner.open_renderers(&session_id, &origin);
                    }
                    return;
                }
                let stripped = crate::speech::voice_hints::strip_trailing_user_blocks(&text);
                let body = crate::speech::voice_hints::voice_plain_text(&stripped);
                let line = format!(
                    "🖥 <i>(PPM)</i> {}{}",
                    escape_html(&redact_for_telegram(&strip_html(body.trim()))),
                    if image_count > 0 { format!(" <i>[+{image_count} image{}]</i>", if image_count == 1 { "" } else { "s" }) } else { String::new() }
                );
                for chat in chats {
                    inner.enqueue_line(&chat, line.clone(), "ws");
                }
                inner.open_renderers(&session_id, &origin);
            }
            Lifecycle::Stream { session_id, event } => {
                // A subagent's words are not the answer.
                if event.get("parentToolUseId").is_some_and(|v| !v.is_null()) {
                    return;
                }
                let held = inner.wake_gate.lock().unwrap().is_held(&session_id);
                if held {
                    match event["type"].as_str() {
                        Some("tool_use") => {
                            if let Some(tool) = event["tool"].as_str().or(event["name"].as_str()) {
                                inner.wake_gate.lock().unwrap().tool(&session_id, tool);
                            }
                        }
                        Some("text") => {
                            let delta = event["content"].as_str().or(event["text"].as_str()).unwrap_or("");
                            let released = inner.wake_gate.lock().unwrap().text(&session_id, delta);
                            if let Some(h) = released {
                                inner.release_wake(&session_id, h);
                            }
                        }
                        _ => {}
                    }
                    return;
                }
                match event["type"].as_str() {
                    Some("text") => {
                        let delta = event["content"].as_str().or(event["text"].as_str()).unwrap_or("");
                        inner.each_renderer(&session_id, |r| r.text(delta));
                    }
                    Some("tool_use") => {
                        if let Some(tool) = event["tool"].as_str().or(event["name"].as_str()) {
                            inner.check_trust(&session_id);
                            inner.each_renderer(&session_id, |r| r.tool(tool));
                            if !inner.live(&session_id).is_empty() {
                                if let Some(wn) = inner.wait_notes.get() {
                                    wn.tool_started(&session_id, &event);
                                }
                            }
                        }
                    }
                    Some("tool_result") => {
                        if let Some(wn) = inner.wait_notes.get() {
                            wn.tool_ended(event["toolUseId"].as_str());
                        }
                    }
                    _ => {}
                }
            }
            Lifecycle::TurnEnded { session_id, outcome, final_text, error, turn_still_running, origin, .. } => {
                // A message queued behind this one keeps the turn going: its answer is written when that ends.
                if turn_still_running {
                    return;
                }
                if let Some(wn) = inner.wait_notes.get() {
                    wn.turn_ended(&session_id);
                }
                let (was_held, released) = {
                    let mut gate = inner.wake_gate.lock().unwrap();
                    if gate.is_held(&session_id) {
                        (true, gate.end_with_final(&session_id, outcome.clone(), final_text.as_deref()))
                    } else {
                        (false, None)
                    }
                };
                if was_held {
                    match released {
                        Some(held) => inner.release_wake(&session_id, held),
                        None => {
                            inner.answer_turns.lock().unwrap().remove(&session_id);
                            // A turn ended with nothing on the phone: no earlier answer takes a later suggestion.
                            let buttons = inner.suggestions.lock().unwrap().clone();
                            if let Some(buttons) = buttons {
                                buttons.turn_ended(&session_id, &[]);
                            }
                            return;
                        }
                    }
                }
                let footer = match outcome {
                    TurnOutcome::Failed => format!("⚠️ {}", escape_html(&redact_for_telegram(error.as_deref().unwrap_or("The turn failed.")))),
                    TurnOutcome::Stopped => "⏹ Stopped.".to_owned(),
                    TurnOutcome::Done => String::new(),
                };
                let mut finishing: Vec<(String, Renderer)> = Vec::new();
                for chat in inner.chats_for(&session_id) {
                    let key = (session_id.clone(), chat.clone());
                    let existing = inner.turns.lock().unwrap().remove(&key);
                    let renderer = match existing {
                        Some(r) => r,
                        // The answer arrived whole (nothing streamed): write it as a turn of its own.
                        None => {
                            let Some(text) = final_text.as_deref().filter(|t| !t.trim().is_empty()) else {
                                if !footer.is_empty() {
                                    finishing.push((chat.clone(), inner.renderer(&session_id, &chat, origin.as_deref())));
                                }
                                continue;
                            };
                            let r = inner.renderer(&session_id, &chat, origin.as_deref());
                            r.text(text);
                            r
                        }
                    };
                    finishing.push((chat, renderer));
                }
                // Told before the answers are finished, so a last page sent at once still finds its turn.
                let buttons = inner.suggestions.lock().unwrap().clone();
                if let Some(buttons) = buttons {
                    buttons.turn_ended(&session_id, &finishing);
                }
                for (_, renderer) in &finishing {
                    renderer.finish(&footer);
                }
                // The final pages go out after this, recorded against the turn as it was judged during it.
                inner.answer_turns.lock().unwrap().remove(&session_id);
            }
            Lifecycle::Migrated { old_session_id, new_session_id } => {
                inner.wake_gate.lock().unwrap().rename(&old_session_id, &new_session_id);
                if let Some(wn) = inner.wait_notes.get() {
                    wn.renamed(&old_session_id, &new_session_id);
                }
                if let Some(buttons) = inner.suggestions.lock().unwrap().as_ref() {
                    buttons.renamed(&old_session_id, &new_session_id);
                }
                rename_answer_session(&old_session_id, &new_session_id);
                {
                    let mut at = inner.answer_turns.lock().unwrap();
                    if let Some(turn) = at.remove(&old_session_id) {
                        turn.set_session_id(&new_session_id);
                        at.insert(new_session_id.clone(), turn);
                    }
                }
                let mut turns = inner.turns.lock().unwrap();
                let moved: Vec<_> = turns.keys().filter(|(s, _)| *s == old_session_id).cloned().collect();
                for key in moved {
                    if let Some(r) = turns.remove(&key) {
                        turns.insert((new_session_id.clone(), key.1), r);
                    }
                }
                drop(turns);
                inner.chats.lock().unwrap().clear();
            }
            // The session's approval and question cards go to every chat bound to it, and leave again when answered anywhere.
            Lifecycle::ApprovalShown { session_id, card, .. } => {
                let Some(cards) = inner.approvals.lock().unwrap().clone() else { return };
                for chat in inner.chats_for(&session_id) {
                    cards.shown(&chat, &session_id, &card);
                }
            }
            Lifecycle::ApprovalResolved { request_id, approved, reason, by, answers, .. } => {
                if let Some(desk) = inner.desk.lock().unwrap().clone() {
                    desk.remove_everywhere(&format!("db:{request_id}"));
                }
                if let Some(cards) = inner.approvals.lock().unwrap().clone() {
                    cards.resolved(&request_id, approved, &reason, by.as_deref(), answers.as_ref());
                }
            }
            // The bound chats get only the cards in front of the session (`approval_shown`).
            Lifecycle::ApprovalQueued { .. } | Lifecycle::PpmOnlyCardShown { .. } | Lifecycle::McpSignInNeeded { .. } | Lifecycle::Woken { .. } => {}
        }
    }
}

impl Inner {
    fn chats_for(&self, session_id: &str) -> Vec<String> {
        let now = (self.now_ms)();
        if let Some((at, chats)) = self.chats.lock().unwrap().get(session_id) {
            if now - at < CHATS_TTL_MS {
                return chats.clone();
            }
        }
        let chats = self.backend.chats_for(session_id);
        self.chats.lock().unwrap().insert(session_id.to_owned(), (now, chats.clone()));
        chats
    }

    fn answer_turn(&self, session_id: &str) -> AnswerTurn {
        let mut map = self.answer_turns.lock().unwrap();
        map.entry(session_id.to_owned())
            .or_insert_with(|| {
                let turn = AnswerTurn::new(session_id, true);
                note_answer_turn(&turn);
                turn
            })
            .clone()
    }

    fn check_trust(&self, session_id: &str) {
        let turn = self.answer_turns.lock().unwrap().get(session_id).cloned();
        let Some(turn) = turn else { return };
        if !turn.is_trusted() {
            return;
        }
        let checker = self.turn_untrusted.lock().unwrap().clone();
        let untrusted = checker.map(|f| f(session_id)).unwrap_or(true);
        if untrusted {
            turn.mark_untrusted();
        }
    }

    fn enqueue_line(&self, chat: &str, html: String, origin: &str) {
        let silence = self.silence.lock().unwrap().clone();
        let silent_flag: Option<Arc<dyn Fn() -> bool + Send + Sync>> = silence.map(|s| {
            if origin == "ws" { s.enabled } else { s.in_ppm }
        });
        let mut opts = SendTaskOptions::new("PPM line");
        opts.resend_once = false;
        opts.silent = silent_flag;
        let task = send_message_task(&self.queue, chat, Message { html, markup: None, fallback_html: None, reply_to: None }, opts);
        self.queue.enqueue(chat, task);
    }

    fn live(&self, session_id: &str) -> Vec<Renderer> {
        let allowed = self.chats_for(session_id);
        let turns = self.turns.lock().unwrap();
        turns
            .iter()
            .filter(|((s, c), r)| s == session_id && allowed.contains(c) && !r.is_finished())
            .map(|(_, r)| r.clone())
            .collect()
    }

    fn release_wake(&self, session_id: &str, held: Held) {
        let line = held.line.unwrap_or_else(|| WATCH_NEWS_LINE.to_owned());
        for chat in self.chats_for(session_id) {
            self.enqueue_line(&chat, line.clone(), "watch");
            let key = (session_id.to_owned(), chat.clone());
            let renderer = {
                let mut turns = self.turns.lock().unwrap();
                match turns.get(&key) {
                    Some(r) if !r.is_finished() => r.clone(),
                    _ => {
                        let r = self.renderer(session_id, &chat, Some("watch"));
                        r.start();
                        turns.insert(key, r.clone());
                        r
                    }
                }
            };
            for tool in &held.tools {
                renderer.tool(tool);
            }
            if !held.text.is_empty() {
                renderer.text(&held.text);
            }
        }
    }

    fn renderer(&self, session_id: &str, chat: &str, origin: Option<&str>) -> Renderer {
        let backend = self.backend.clone();
        let silence = self.silence.lock().unwrap().clone();
        let turn = self.answer_turn(session_id);
        self.check_trust(session_id);
        let chat_for_msg = chat.to_owned();
        let turn_for_msg = turn;
        // The renderer tells the suggestion's button where its answer's last page went; it holds itself only weakly.
        let me: Arc<OnceLock<WeakRenderer>> = Arc::default();
        let on_final: Option<Arc<dyn Fn(i64) + Send + Sync>> = self.suggestions.lock().unwrap().clone().map(|buttons| {
            let (me, chat) = (me.clone(), chat.to_owned());
            Arc::new(move |message_id| {
                if let Some(renderer) = me.get().and_then(WeakRenderer::upgrade) {
                    buttons.page_sent(&chat, &renderer, message_id);
                }
            }) as Arc<dyn Fn(i64) + Send + Sync>
        });
        let renderer = Renderer::new(RenderDeps {
            queue: self.queue.clone(),
            state: self.store.clone(),
            chat_id: chat.to_owned(),
            origin: origin.unwrap_or("ws").to_owned(),
            show_tool_calls: Arc::new(move || backend.show_tool_calls()),
            on_delivered: None,
            on_message: Some(Arc::new(move |msg_id| {
                super::recent_sent::record_answer(&chat_for_msg, msg_id, turn_for_msg.key());
                record_answer_message(&chat_for_msg, msg_id, turn_for_msg.clone());
            })),
            on_final,
            now_ms: self.now_ms.clone(),
            prime_paths: self.prime_paths.lock().unwrap().clone(),
            silent: turn_silence(origin, silence.as_ref()),
        });
        let _ = me.set(renderer.downgrade());
        renderer
    }

    /// Opens the turn's draft ("…") in every bound chat that has none running yet, for a turn started by `origin`.
    fn open_renderers(&self, session_id: &str, origin: &str) {
        for chat in self.chats_for(session_id) {
            let key = (session_id.to_owned(), chat.clone());
            let mut turns = self.turns.lock().unwrap();
            if turns.get(&key).is_some_and(|r| !r.is_finished()) {
                continue;
            }
            let r = self.renderer(session_id, &chat, Some(origin));
            r.start();
            turns.insert(key, r);
        }
    }

    /// Runs `f` on the session's renderer in every bound chat, opening one where the turn has none yet.
    fn each_renderer(&self, session_id: &str, f: impl Fn(&Renderer)) {
        let origin = self.control.turn_origin(session_id);
        for chat in self.chats_for(session_id) {
            let key = (session_id.to_owned(), chat.clone());
            let renderer = {
                let mut turns = self.turns.lock().unwrap();
                match turns.get(&key) {
                    Some(r) if !r.is_finished() => r.clone(),
                    _ => {
                        let r = self.renderer(session_id, &chat, origin.as_deref());
                        r.start();
                        turns.insert(key, r.clone());
                        r
                    }
                }
            };
            self.check_trust(session_id);
            f(&renderer);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        client::fake::*,
        inbound::tests::FakeBackend,
        ports::{BoxFut, Delivery, SendRequest},
        send_queue::Options,
        state::State,
    };
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    struct Control(Mutex<Option<String>>);
    impl ChatControl for Control {
        fn send_user_message(&self, _: SendRequest) -> BoxFut<Result<Delivery, String>> {
            Box::pin(async { Ok(Delivery::Started) })
        }
        fn cancel_turn(&self, _: &str, _: &'static str) -> BoxFut<bool> {
            Box::pin(async { false })
        }
        fn is_running(&self, _: &str) -> bool {
            false
        }
        fn turn_origin(&self, _: &str) -> Option<String> {
            self.0.lock().unwrap().clone()
        }
    }

    struct Rig {
        fake: Arc<Fake>,
        queue: SendQueue,
        mirror: Mirror,
        control: Arc<Control>,
    }
    fn rig() -> Rig {
        let fake = Fake::new();
        let queue = SendQueue::new(Arc::new(unthrottled(&fake)), Options { can_send: Arc::new(|_| true), scale: |_| Duration::ZERO });
        let backend = FakeBackend::default();
        *backend.chats.lock().unwrap() = vec!["5".into()];
        let control = Arc::new(Control(Mutex::new(Some("telegram".into()))));
        let mirror = Mirror::new(
            Arc::new(backend),
            control.clone(),
            queue.clone(),
            Store::new(State::default(), Arc::new(|_| {})),
            Arc::new(|| 0),
        );
        Rig { fake, queue, mirror, control }
    }
    fn ended(outcome: TurnOutcome, error: Option<&str>, still: bool, origin: Option<&str>) -> Lifecycle {
        Lifecycle::TurnEnded {
            session_id: "s1".into(),
            outcome,
            final_text: None,
            error: error.map(str::to_owned),
            cancelled_by: None,
            turn_still_running: still,
            origin: origin.map(str::to_owned),
            stop: None,
        }
    }
    fn text(t: &str) -> Lifecycle {
        Lifecycle::Stream { session_id: "s1".into(), event: json!({"type":"text","content":t}) }
    }

    fn user(origin: &str) -> Lifecycle {
        Lifecycle::UserMessage {
            session_id: "s1".into(),
            project_name: "__assistant__".into(),
            text: "deploy <b>it</b>".into(),
            origin: origin.into(),
            trace_origin: None,
            image_count: 2,
        }
    }

    #[tokio::test]
    async fn typed_in_ppm_shows_a_line_then_the_answers_draft() {
        let r = rig();
        r.mirror.handle(user("ws"));
        r.queue.when_idle().await;
        assert_eq!(r.fake.texts(), ["🖥 <i>(PPM)</i> deploy it <i>[+2 images]</i>", "…"]);
    }

    #[tokio::test]
    async fn a_message_from_telegram_or_a_schedule_shows_no_line_but_opens_the_draft_at_once() {
        for origin in ["telegram", "schedule"] {
            let r = rig();
            r.mirror.handle(user(origin));
            r.queue.when_idle().await;
            assert_eq!(r.fake.texts(), ["…"], "{origin}: the phone sees the Assistant at work before its first words");
            r.mirror.handle(text("Done."));
            r.mirror.handle(ended(TurnOutcome::Done, None, false, Some(origin)));
            r.queue.when_idle().await;
            assert_eq!(r.fake.texts(), ["…"], "{origin}: the answer replaces the draft in the same message");
            assert_eq!(r.fake.sent("editMessageText").last().unwrap()["text"], "Done.");
        }
    }

    #[tokio::test]
    async fn a_watch_turn_opens_nothing_until_it_has_news() {
        let r = rig();
        r.mirror.handle(user("watch"));
        r.queue.when_idle().await;
        // Held by WakeTurnGate until the turn speaks something other than `[no reply]`.
        assert!(r.fake.texts().is_empty());
        r.mirror.handle(text("Actual news"));
        r.queue.when_idle().await;
        assert_eq!(r.fake.texts(), ["🔔 PPM: news about a watched chat", "Actual news …"]);
    }

    #[tokio::test]
    async fn a_turn_streams_into_one_draft_and_ends_with_its_footer_per_outcome() {
        for (outcome, error, footer) in [
            (TurnOutcome::Done, None, ""),
            (TurnOutcome::Stopped, None, "⏹ Stopped."),
            (TurnOutcome::Failed, Some("boom <x>"), "⚠️ boom &lt;x&gt;"),
        ] {
            let r = rig();
            r.mirror.handle(text("Hello "));
            r.mirror.handle(Lifecycle::Stream { session_id: "s1".into(), event: json!({"type":"text","content":"sub","parentToolUseId":"t1"}) });
            r.mirror.handle(text("there"));
            r.mirror.handle(Lifecycle::Stream { session_id: "s1".into(), event: json!({"type":"tool_use","tool":"mcp__ppm-assistant__chat_search"}) });
            assert!(r.mirror.telling("s1"));
            r.queue.when_idle().await;
            r.mirror.handle(ended(outcome, error, false, Some("telegram")));
            r.queue.when_idle().await;
            assert!(!r.mirror.telling("s1"));
            assert_eq!(r.fake.texts(), ["Hello there\n🔧 <code>chat_search</code> …"], "one draft only, the burst coalesced");
            let last = r.fake.sent("editMessageText").last().unwrap()["text"].as_str().unwrap().to_owned();
            let expect = if footer.is_empty() { "Hello there\n🔧 <code>chat_search</code>".to_owned() } else { format!("Hello there\n🔧 <code>chat_search</code>\n\n{footer}") };
            assert_eq!(last, expect);
        }
    }

    #[tokio::test]
    async fn a_turn_still_running_is_not_ended_and_a_whole_answer_is_written_as_its_own_turn() {
        let r = rig();
        r.mirror.handle(text("part"));
        r.mirror.handle(ended(TurnOutcome::Done, None, true, Some("telegram")));
        r.queue.when_idle().await;
        assert!(r.mirror.telling("s1"), "a queued message keeps the turn going");
        r.mirror.handle(ended(TurnOutcome::Done, None, false, Some("telegram")));
        r.queue.when_idle().await;
        let r = rig();
        r.mirror.handle(Lifecycle::TurnEnded {
            session_id: "s1".into(),
            outcome: TurnOutcome::Done,
            final_text: Some("whole answer".into()),
            error: None,
            cancelled_by: None,
            turn_still_running: false,
            origin: None,
            stop: None,
        });
        r.queue.when_idle().await;
        assert_eq!(r.fake.texts(), ["whole answer"]);
    }

    #[tokio::test]
    async fn a_watch_turn_ends_as_a_new_message_and_the_origin_comes_from_control_or_the_event() {
        let r = rig();
        *r.control.0.lock().unwrap() = Some("watch".into());
        r.mirror.handle(text("news"));
        r.queue.when_idle().await;
        r.mirror.handle(ended(TurnOutcome::Done, None, false, Some("watch")));
        r.queue.when_idle().await;
        assert_eq!(r.fake.texts(), ["news …", "news"]);
        assert_eq!(r.fake.sent("deleteMessage").len(), 1);
    }

    #[tokio::test]
    async fn a_migrated_session_keeps_its_draft_and_cards_are_not_relayed() {
        let r = rig();
        r.mirror.handle(text("hi"));
        r.queue.when_idle().await;
        r.mirror.handle(Lifecycle::Migrated { old_session_id: "s1".into(), new_session_id: "s2".into() });
        assert!(!r.mirror.telling("s1") && r.mirror.telling("s2"));
        r.mirror.handle(Lifecycle::ApprovalShown { session_id: "s2".into(), request_id: "a".into(), card: json!({}) });
        r.mirror.handle(Lifecycle::ApprovalResolved { session_id: "s2".into(), request_id: "a".into(), approved: true, reason: String::new(), by: None, answers: None });
        r.queue.when_idle().await;
        assert_eq!(r.fake.texts(), ["hi …"], "nothing sent for a card when no card service is attached");
    }

    #[tokio::test]
    async fn a_session_s_cards_reach_its_bound_chats_and_close_when_resolved_anywhere() {
        let r = rig();
        r.mirror.set_approvals(ApprovalCards::for_backend(
            r.queue.clone(),
            Arc::new(super::super::buttons::Codes::system_clock()),
            Store::new(State::default(), Arc::new(|_| {})),
            Arc::new(FakeBackend::default()),
            Arc::new(|| 0),
        ));
        let card = json!({"requestId": "a1", "tool": "Bash", "input": {"command": "ls"}, "isQuestion": false});
        r.mirror.handle(Lifecycle::ApprovalShown { session_id: "s1".into(), request_id: "a1".into(), card });
        r.queue.when_idle().await;
        assert_eq!(r.fake.texts().len(), 1, "one card, in the one chat bound to s1");
        assert!(r.fake.texts()[0].starts_with("🔐 <b>"));
        // Another session's card has no bound chat here.
        r.mirror.handle(Lifecycle::ApprovalShown { session_id: "other".into(), request_id: "a2".into(), card: json!({"requestId": "a2", "tool": "Bash", "input": {"command": "ls"}, "isQuestion": false}) });
        r.mirror.handle(Lifecycle::ApprovalResolved { session_id: "s1".into(), request_id: "a1".into(), approved: false, reason: "turn_ended".into(), by: None, answers: None });
        r.queue.when_idle().await;
        let edit = r.fake.sent("editMessageText").pop().unwrap();
        assert!(edit["text"].as_str().unwrap().ends_with("<i>No longer waiting: the turn ended.</i>"), "{edit}");
    }

    #[tokio::test]
    async fn the_bus_is_read_until_it_closes() {
        let r = rig();
        let (tx, rx) = broadcast::channel(16);
        let handle = r.mirror.spawn(rx);
        tx.send(text("via bus")).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        r.queue.when_idle().await;
        assert_eq!(r.fake.texts(), ["via bus …"]);
        drop(tx);
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn silence_follows_origin_for_mirrored_lines_and_turns() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let r = rig();
        let enabled = Arc::new(AtomicBool::new(true));
        let in_ppm = Arc::new(AtomicBool::new(false));
        let (e_ref, p_ref) = (enabled.clone(), in_ppm.clone());
        r.mirror.set_silence(Silence {
            enabled: Arc::new(move || e_ref.load(Ordering::SeqCst)),
            in_ppm: Arc::new(move || p_ref.load(Ordering::SeqCst)),
        });

        // A watch's news follows in_ppm() once released (a separate turn, before anything typed in PPM).
        r.mirror.handle(Lifecycle::UserMessage { session_id: "s1".into(), project_name: "__assistant__".into(), text: "news".into(), origin: "watch".into(), trace_origin: None, image_count: 0 });
        r.mirror.handle(text("watch update"));
        r.queue.when_idle().await;
        r.mirror.handle(ended(TurnOutcome::Done, None, false, Some("watch")));
        r.queue.when_idle().await;
        let sends = r.fake.sent("sendMessage");
        assert!(!sends.is_empty());
        assert!(sends[0].get("disable_notification").is_none(), "watch line follows in_ppm()");
        let n = sends.len();

        // A message typed in PPM: its line and the answer's draft are silent whenever the switch is on (even if
        // in_ppm is false).
        r.mirror.handle(Lifecycle::UserMessage { session_id: "s1".into(), project_name: "__assistant__".into(), text: "from ppm".into(), origin: "ws".into(), trace_origin: None, image_count: 0 });
        r.queue.when_idle().await;
        let sends = r.fake.sent("sendMessage");
        assert_eq!(sends.len(), n + 2);
        assert_eq!(sends[n]["disable_notification"], true, "ws mirrored line follows enabled()");
        assert_eq!(sends[n + 1]["text"], "…", "the answer's draft opens with the message");
        assert_eq!(sends[n + 1]["disable_notification"], true, "ws draft silent");

        // That ws turn: the draft fills in silently, then a loud new final when the user has left PPM (in_ppm=false).
        let deletes = r.fake.sent("deleteMessage").len();
        *r.control.0.lock().unwrap() = Some("ws".into());
        r.mirror.handle(text("ws reply"));
        r.queue.when_idle().await;
        r.mirror.handle(ended(TurnOutcome::Done, None, false, Some("ws")));
        r.queue.when_idle().await;
        let sends = r.fake.sent("sendMessage");
        assert_eq!(sends.len(), n + 3);
        assert!(sends[n + 2].get("disable_notification").is_none(), "ws final loud when away");
        assert_eq!(r.fake.sent("deleteMessage").len(), deletes + 1, "the silent draft gives way to the loud final");
        let n = sends.len();
        let deletes = deletes + 1;

        // telegram turn stays loud even when enabled=true && in_ppm=true.
        in_ppm.store(true, Ordering::SeqCst);
        *r.control.0.lock().unwrap() = Some("telegram".into());
        r.mirror.handle(text("tg reply"));
        r.queue.when_idle().await;
        r.mirror.handle(ended(TurnOutcome::Done, None, false, Some("telegram")));
        r.queue.when_idle().await;
        let sends = r.fake.sent("sendMessage");
        assert_eq!(sends.len(), n + 1);
        assert!(sends[n].get("disable_notification").is_none(), "telegram turn is never silent");

        // unknown origin (None) follows in_ppm(): silent while at PPM, edits in place.
        *r.control.0.lock().unwrap() = None;
        r.mirror.handle(text("unknown origin"));
        r.queue.when_idle().await;
        r.mirror.handle(ended(TurnOutcome::Done, None, false, None));
        r.queue.when_idle().await;
        let sends = r.fake.sent("sendMessage");
        assert_eq!(sends.len(), n + 2);
        assert_eq!(sends[n + 1]["disable_notification"], true);
        assert_eq!(r.fake.sent("deleteMessage").len(), deletes, "silent unknown-origin turn edits in place");
    }

    #[tokio::test]
    async fn wake_gate_suppresses_no_reply_and_releases_manager_news_in_order() {
        let r = rig();
        r.mirror.handle(Lifecycle::UserMessage {
            session_id: "s1".into(),
            project_name: "__assistant__".into(),
            text: NEWS_OPENER.into(),
            origin: "watch".into(),
            trace_origin: None,
            image_count: 0,
        });
        r.mirror.handle(Lifecycle::Stream {
            session_id: "s1".into(),
            event: json!({"type":"tool_use","tool":"projects_list"}),
        });
        r.mirror.handle(text("[no "));
        r.mirror.handle(text("reply]"));
        r.mirror.handle(Lifecycle::TurnEnded {
            session_id: "s1".into(),
            outcome: TurnOutcome::Done,
            final_text: Some("[no reply]".into()),
            error: None,
            cancelled_by: None,
            turn_still_running: false,
            origin: Some("watch".into()),
            stop: None,
        });
        r.queue.when_idle().await;
        assert!(r.fake.texts().is_empty(), "silent [no reply] wake turn sends zero Telegram messages");

        // Real manager news releases MANAGER_NEWS_LINE, held tools, and text in order.
        r.mirror.handle(Lifecycle::UserMessage {
            session_id: "s1".into(),
            project_name: "__assistant__".into(),
            text: NEWS_OPENER.into(),
            origin: "watch".into(),
            trace_origin: None,
            image_count: 0,
        });
        r.mirror.handle(Lifecycle::Stream {
            session_id: "s1".into(),
            event: json!({"type":"tool_use","tool":"ppm_status"}),
        });
        r.mirror.handle(text("Both projects failed tests."));
        r.queue.when_idle().await;
        r.mirror.handle(ended(TurnOutcome::Done, None, false, Some("watch")));
        r.queue.when_idle().await;
        let texts = r.fake.texts();
        assert_eq!(texts[0], MANAGER_NEWS_LINE);
        assert!(texts.last().unwrap().contains("Both projects failed tests."));
        assert!(texts.last().unwrap().contains("ppm_status"));
    }

    #[tokio::test]
    async fn mirror_records_own_answers_and_flips_trust_on_outside_tool() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let fake = Fake::new();
        let queue = SendQueue::new(Arc::new(unthrottled(&fake)), Options { can_send: Arc::new(|_| true), scale: |_| Duration::ZERO });
        let backend = FakeBackend::default();
        *backend.chats.lock().unwrap() = vec!["501".into()];
        let control = Arc::new(Control(Mutex::new(Some("telegram".into()))));
        let mirror = Mirror::new(
            Arc::new(backend),
            control,
            queue.clone(),
            Store::new(State::default(), Arc::new(|_| {})),
            Arc::new(|| 0),
        );
        let untrusted = Arc::new(AtomicBool::new(false));
        let u_ref = untrusted.clone();
        mirror.set_turn_untrusted(Arc::new(move |_| u_ref.load(Ordering::SeqCst)));

        // Clean turn: message recorded as trusted for session "own-mirror-s1".
        mirror.handle(Lifecycle::UserMessage {
            session_id: "own-mirror-s1".into(),
            project_name: "__assistant__".into(),
            text: "hi".into(),
            origin: "telegram".into(),
            trace_origin: None,
            image_count: 0,
        });
        mirror.handle(Lifecycle::Stream {
            session_id: "own-mirror-s1".into(),
            event: json!({"type":"text","content":"clean answer"}),
        });
        queue.when_idle().await;
        // Fake::new() allocates message_id 101 to the first sendMessage.
        let first_id = 101;
        assert_eq!(fake.sent("sendMessage").len(), 1);
        assert_eq!(
            super::super::own_answers::answer_message("501", first_id),
            Some(super::super::own_answers::AnswerSnapshot {
                session_id: "own-mirror-s1".into(),
                trusted: true,
            })
        );

        // Mid-turn outside read flips the already-sent message to untrusted in place.
        untrusted.store(true, Ordering::SeqCst);
        mirror.handle(Lifecycle::Stream {
            session_id: "own-mirror-s1".into(),
            event: json!({"type":"tool_use","tool":"Read","toolUseId":"t1","input":{}}),
        });
        assert_eq!(
            super::super::own_answers::answer_message("501", first_id),
            Some(super::super::own_answers::AnswerSnapshot {
                session_id: "own-mirror-s1".into(),
                trusted: false,
            })
        );

        // Migration renames recorded own answers to the new session id.
        mirror.handle(Lifecycle::Migrated {
            old_session_id: "own-mirror-s1".into(),
            new_session_id: "own-mirror-s2".into(),
        });
        assert_eq!(
            super::super::own_answers::answer_message("501", first_id),
            Some(super::super::own_answers::AnswerSnapshot {
                session_id: "own-mirror-s2".into(),
                trusted: false,
            })
        );
    }

    #[tokio::test]
    async fn mirror_wait_notes_edit_draft_and_clear_on_tool_result() {
        let r = rig();
        let wn = r.mirror.0.wait_notes.get().unwrap();
        wn.set_after_ms(10);
        r.mirror.set_describe_chat(Arc::new(|id| (id == "child-1").then(|| "“Worker” in demo".into())));
        r.mirror.handle(Lifecycle::Stream {
            session_id: "s1".into(),
            event: json!({"type":"tool_use","tool":"mcp__ppm-sessions__send_to_session","toolUseId":"w1","input":{"session_id":"child-1","wait":true}}),
        });
        tokio::time::sleep(Duration::from_millis(40)).await;
        r.queue.when_idle().await;
        let edits: Vec<String> = r
            .fake
            .sent("editMessageText")
            .iter()
            .map(|b| b["text"].as_str().unwrap().to_owned())
            .collect();
        assert!(
            edits.iter().any(|t| t.contains("⏳ <i>Waiting for the chat “Worker” in demo to answer…</i>")),
            "expected wait note on draft: {edits:?}"
        );
        r.mirror.handle(Lifecycle::Stream {
            session_id: "s1".into(),
            event: json!({"type":"tool_result","toolUseId":"w1"}),
        });
        r.queue.when_idle().await;
        let last_edit = r.fake.sent("editMessageText").last().unwrap()["text"].as_str().unwrap().to_owned();
        assert!(!last_edit.contains("⏳"), "tool_result clears wait note: {last_edit}");
    }
}
