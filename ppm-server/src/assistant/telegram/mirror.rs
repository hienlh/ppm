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
    ports::{ChatControl, Lifecycle, Outcome as TurnOutcome},
    redact::redact_for_telegram,
    send_queue::{send_message_task, Message, SendQueue, SendTaskOptions},
    state::Store,
    turn_renderer::{Deps as RenderDeps, Renderer},
};
use crate::notifications::escape_html;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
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
    /// The approval and question cards; none until the bridge hands them over.
    approvals: Mutex<Option<ApprovalCards>>,
    /// The pinned card desk; database approval notices leave it when their approval resolves.
    desk: Mutex<Option<Arc<CardsDesk>>>,
    /// Primes absolute paths in final answers so `markdown_to_telegram_html` turns them into `/files?path=` links.
    prime_paths: Mutex<Option<Arc<dyn Fn(String) -> super::ports::BoxFut<()> + Send + Sync>>>,
    /// Whether the user is at PPM; none leaves every line and turn loud.
    silence: Mutex<Option<Silence>>,
}

impl Mirror {
    pub fn new(
        backend: Arc<dyn Backend>,
        control: Arc<dyn ChatControl>,
        queue: SendQueue,
        store: Store,
        now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Self {
        Self(Arc::new(Inner {
            backend,
            control,
            queue,
            store,
            now_ms,
            chats: Mutex::default(),
            turns: Mutex::default(),
            approvals: Mutex::default(),
            desk: Mutex::default(),
            prime_paths: Mutex::default(),
            silence: Mutex::default(),
        }))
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

    /// Whether the user is at PPM, so mirrored lines and turns go out silently while they are.
    pub fn set_silence(&self, silence: Silence) {
        *self.0.silence.lock().unwrap() = Some(silence);
    }

    /// Reads the bus until it closes or the task is aborted.
    pub fn spawn(&self, mut rx: broadcast::Receiver<Lifecycle>) -> tokio::task::JoinHandle<()> {
        let me = Mirror(self.0.clone());
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(event) => me.handle(event),
                    Err(broadcast::error::RecvError::Lagged(n)) => eprintln!("[telegram] mirror missed {n} lifecycle events"),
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
    }

    pub fn handle(&self, event: Lifecycle) {
        let inner = &self.0;
        match event {
            Lifecycle::UserMessage { session_id, text, origin, image_count, .. } => {
                let line = match origin.as_str() {
                    "ws" => {
                        let stripped = crate::speech::voice_hints::strip_trailing_user_blocks(&text);
                        let plain = crate::speech::voice_hints::voice_plain_text(&stripped);
                        format!(
                            "🖥 <i>(PPM)</i> {}{}",
                            escape_html(&redact_for_telegram(&strip_html(plain.trim()))),
                            if image_count > 0 { format!(" <i>[+{image_count} image{}]</i>", if image_count == 1 { "" } else { "s" }) } else { String::new() }
                        )
                    }
                    "watch" => "🔔 PPM: news about a watched chat".to_owned(),
                    // A message from Telegram is already on the phone; schedules and sessions speak through their answer.
                    _ => return,
                };
                let silence = inner.silence.lock().unwrap().clone();
                let silent_flag: Option<Arc<dyn Fn() -> bool + Send + Sync>> = silence.map(|s| {
                    if origin == "ws" { s.enabled } else { s.in_ppm }
                });
                for chat in inner.chats_for(&session_id) {
                    let mut opts = SendTaskOptions::new("PPM line");
                    opts.resend_once = false;
                    opts.silent = silent_flag.clone();
                    let task = send_message_task(&inner.queue, &chat, Message { html: line.clone(), markup: None, fallback_html: None, reply_to: None }, opts);
                    inner.queue.enqueue(&chat, task);
                }
            }
            Lifecycle::Stream { session_id, event } => {
                // A subagent's words are not the answer.
                if event.get("parentToolUseId").is_some_and(|v| !v.is_null()) {
                    return;
                }
                match event["type"].as_str() {
                    Some("text") => {
                        let delta = event["content"].as_str().or(event["text"].as_str()).unwrap_or("");
                        inner.each_renderer(&session_id, |r| r.text(delta));
                    }
                    Some("tool_use") => {
                        if let Some(tool) = event["tool"].as_str().or(event["name"].as_str()) {
                            inner.each_renderer(&session_id, |r| r.tool(tool));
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
                let footer = match outcome {
                    TurnOutcome::Failed => format!("⚠️ {}", escape_html(&redact_for_telegram(error.as_deref().unwrap_or("The turn failed.")))),
                    TurnOutcome::Stopped => "⏹ Stopped.".to_owned(),
                    TurnOutcome::Done => String::new(),
                };
                for chat in inner.chats_for(&session_id) {
                    let key = (session_id.clone(), chat.clone());
                    let existing = inner.turns.lock().unwrap().remove(&key);
                    let renderer = match existing {
                        Some(r) => r,
                        // The answer arrived whole (nothing streamed): write it as a turn of its own.
                        None => {
                            let Some(text) = final_text.as_deref().filter(|t| !t.trim().is_empty()) else {
                                if footer.is_empty() {
                                    continue;
                                }
                                let r = inner.renderer(&chat, origin.as_deref());
                                r.finish(&footer);
                                continue;
                            };
                            let r = inner.renderer(&chat, origin.as_deref());
                            r.text(text);
                            r
                        }
                    };
                    renderer.finish(&footer);
                }
            }
            Lifecycle::Migrated { old_session_id, new_session_id } => {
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
            Lifecycle::ApprovalQueued { .. } | Lifecycle::PpmOnlyCardShown { .. } | Lifecycle::McpSignInNeeded { .. } => {}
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

    fn renderer(&self, chat: &str, origin: Option<&str>) -> Renderer {
        let backend = self.backend.clone();
        let silence = self.silence.lock().unwrap().clone();
        Renderer::new(RenderDeps {
            queue: self.queue.clone(),
            state: self.store.clone(),
            chat_id: chat.to_owned(),
            origin: origin.unwrap_or("ws").to_owned(),
            show_tool_calls: Arc::new(move || backend.show_tool_calls()),
            on_delivered: None,
            now_ms: self.now_ms.clone(),
            prime_paths: self.prime_paths.lock().unwrap().clone(),
            silent: turn_silence(origin, silence.as_ref()),
        })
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
                        let r = self.renderer(&chat, origin.as_deref());
                        r.start();
                        turns.insert(key, r.clone());
                        r
                    }
                }
            };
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

    #[tokio::test]
    async fn typed_in_ppm_shows_a_line_and_telegram_and_schedules_show_none() {
        let r = rig();
        for origin in ["ws", "telegram", "schedule", "watch"] {
            r.mirror.handle(Lifecycle::UserMessage {
                session_id: "s1".into(),
                text: "deploy <b>it</b>".into(),
                origin: origin.into(),
                trace_origin: None,
                image_count: 2,
            });
        }
        r.queue.when_idle().await;
        assert_eq!(r.fake.texts(), ["🖥 <i>(PPM)</i> deploy it <i>[+2 images]</i>", "🔔 PPM: news about a watched chat"]);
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

        // ws line is silent whenever switch is on (even if in_ppm is false); watch line follows in_ppm.
        r.mirror.handle(Lifecycle::UserMessage { session_id: "s1".into(), text: "from ppm".into(), origin: "ws".into(), trace_origin: None, image_count: 0 });
        r.mirror.handle(Lifecycle::UserMessage { session_id: "s1".into(), text: "news".into(), origin: "watch".into(), trace_origin: None, image_count: 0 });
        r.queue.when_idle().await;
        let sends = r.fake.sent("sendMessage");
        assert_eq!(sends.len(), 2);
        assert_eq!(sends[0]["disable_notification"], true, "ws mirrored line follows enabled()");
        assert!(sends[1].get("disable_notification").is_none(), "watch line follows in_ppm()");

        // ws turn: silent draft (enabled=true), then loud new final when user left PPM (in_ppm=false).
        *r.control.0.lock().unwrap() = Some("ws".into());
        r.mirror.handle(text("ws reply"));
        r.queue.when_idle().await;
        r.mirror.handle(ended(TurnOutcome::Done, None, false, Some("ws")));
        r.queue.when_idle().await;
        let sends = r.fake.sent("sendMessage");
        assert_eq!(sends.len(), 4);
        assert_eq!(sends[2]["disable_notification"], true, "ws draft silent");
        assert!(sends[3].get("disable_notification").is_none(), "ws final loud when away");
        assert_eq!(r.fake.sent("deleteMessage").len(), 1);

        // telegram turn stays loud even when enabled=true && in_ppm=true.
        in_ppm.store(true, Ordering::SeqCst);
        *r.control.0.lock().unwrap() = Some("telegram".into());
        r.mirror.handle(text("tg reply"));
        r.queue.when_idle().await;
        r.mirror.handle(ended(TurnOutcome::Done, None, false, Some("telegram")));
        r.queue.when_idle().await;
        let sends = r.fake.sent("sendMessage");
        assert_eq!(sends.len(), 5);
        assert!(sends[4].get("disable_notification").is_none(), "telegram turn is never silent");

        // unknown origin (None) follows in_ppm(): silent while at PPM, edits in place.
        *r.control.0.lock().unwrap() = None;
        r.mirror.handle(text("unknown origin"));
        r.queue.when_idle().await;
        r.mirror.handle(ended(TurnOutcome::Done, None, false, None));
        r.queue.when_idle().await;
        let sends = r.fake.sent("sendMessage");
        assert_eq!(sends.len(), 6);
        assert_eq!(sends[5]["disable_notification"], true);
        assert_eq!(r.fake.sent("deleteMessage").len(), 1, "silent unknown-origin turn edits in place");
    }
}
