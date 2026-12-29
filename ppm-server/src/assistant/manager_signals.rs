//! Late replies: a manager chat answering a message from the Assistant that nothing waited for is news for that
//! Assistant session (`manager-signals.ts` → `expectReply` / `onTurnEnded`, and `createLateReplySource` in
//! `manager-wake-sources.ts`).
//!
//! `send_to_session` and `create_session { manager }` tell this tracker when an Assistant message to a manager went
//! unclaimed (`note_manager_asked`, the reference's `noteManagerAsked` hook). The manager's next turn end (or the one
//! after, when the message was queued behind a running turn) is then a late reply, if it finished with text. The
//! replies are kept in memory, as in the reference: after a restart the answer is still in the manager chat, where
//! `session_status` reads it.
//!
//! The cards every chat of a project waits on are mirrored for the Assistant (`onApprovalShown` and the other approval
//! listeners of `manager-signals.ts`, built in `waiting_cards.rs`): a manager chat's as its manager's card, an ordinary
//! chat's with `chat`. A card still in front of its chat after `APPROVAL_OVERDUE_MS` is marked overdue.
//!
//! A manager turn that failed becomes a `failed` card after `FAILED_CARD_GRACE_MS`, unless the manager reported in
//! between. A turn the user stopped, or one cut short by a rate limit or an overloaded provider, gets none.
use super::{
    telegram::ports::{Lifecycle, Outcome},
    waiting_cards::{self, CardOps, CardOwner},
    wake::{WakeItem, WakeSource},
};
use crate::chat::approval_overdue::{Clock, Deps as OverdueDeps, OverdueTimers, TokioClock};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, RwLock,
};

const MAX_ATTEMPTS: u32 = 3;
const MAX_LATE_REPLIES: usize = 200;
const MAX_EXPECTED: usize = 200;
const EXPECT_TTL_MS: i64 = 24 * 60 * 60_000;

type Canon = Arc<dyn Fn(&str) -> String + Send + Sync>;

#[derive(Clone, Debug, PartialEq)]
pub struct LateReply {
    pub assistant_session_id: String,
    pub manager_session_id: String,
    pub project: String,
    pub text: String,
    pub at: i64,
    /// The turn also answered the user's reply on a card, and PPM sent them that answer already.
    pub user_has_answer: bool,
}

struct Kept {
    reply: LateReply,
    key: String,
    attempts: u32,
}

/// The wake queue's `late-replies` source (`createLateReplySource`).
pub struct LateReplySource {
    replies: Mutex<Vec<Kept>>,
    canon: Canon,
    on_news: Arc<dyn Fn(&str) + Send + Sync>,
}

impl LateReplySource {
    pub fn new(canon: Canon, on_news: Arc<dyn Fn(&str) + Send + Sync>) -> Arc<Self> {
        Arc::new(Self { replies: Mutex::default(), canon, on_news })
    }

    /// The source for `queue`, scheduling it on news. The queue holds its sources, so the source keeps only a weak
    /// reference back: a stopped and dropped queue is freed with the source and the replies still waiting in it.
    pub fn for_queue(canon: Canon, queue: &super::wake::WakeQueue) -> Arc<Self> {
        let weak = queue.downgrade();
        Self::new(canon, Arc::new(move |id| if let Some(q) = weak.upgrade() { q.schedule(id) }))
    }

    pub fn add(&self, reply: LateReply) {
        let session = reply.assistant_session_id.clone();
        {
            let mut replies = self.replies.lock().unwrap();
            replies.push(Kept { reply, key: uuid::Uuid::new_v4().to_string(), attempts: 0 });
            if replies.len() > MAX_LATE_REPLIES {
                let extra = replies.len() - MAX_LATE_REPLIES;
                replies.drain(..extra);
            }
        }
        (self.on_news)(&session);
    }

    #[cfg(test)]
    pub fn size(&self) -> usize {
        self.replies.lock().unwrap().len()
    }

    fn remove(&self, items: &[WakeItem]) {
        self.replies.lock().unwrap().retain(|r| !items.iter().any(|i| i.key == r.key));
    }
}

/// The wake queue name of [`LateReplySource`].
pub(crate) const LATE_REPLY_SOURCE_NAME: &str = "late-replies";

impl WakeSource for LateReplySource {
    fn name(&self) -> &'static str {
        LATE_REPLY_SOURCE_NAME
    }

    fn sessions(&self) -> Vec<String> {
        let mut out: Vec<String> = vec![];
        for r in self.replies.lock().unwrap().iter() {
            if !out.contains(&r.reply.assistant_session_id) {
                out.push(r.reply.assistant_session_id.clone());
            }
        }
        out
    }

    fn pending(&self, session_id: &str) -> Vec<WakeItem> {
        let id = (self.canon)(session_id);
        // `canon` reads the chats, so the replies are copied out and matched with this lock released (`chat::socket`'s lock order).
        let kept: Vec<(String, LateReply)> = self.replies.lock().unwrap().iter().map(|r| (r.key.clone(), r.reply.clone())).collect();
        kept.into_iter()
            .filter(|(_, reply)| (self.canon)(&reply.assistant_session_id) == id)
            .map(|(key, reply)| Kept { reply, key, attempts: 0 })
            .map(|r| {
                let mut news = json!({
                    "kind": "late_reply", "key": r.key, "project": r.reply.project, "sessionId": r.reply.manager_session_id,
                    "at": r.reply.at, "text": r.reply.text,
                });
                if r.reply.user_has_answer {
                    news["userHasAnswer"] = json!(true);
                }
                WakeItem { key: r.key.clone(), at: r.reply.at, urgent: false, cap_exempt: false, watch: None, news: Some(news) }
            })
            .collect()
    }

    fn delivered(&self, _session_id: &str, items: &[WakeItem], _text: &str) {
        self.remove(items);
    }

    fn ended(&self, _session_id: &str, items: &[WakeItem], _by: &str) {
        self.remove(items);
    }

    fn failed(&self, _session_id: &str, items: &[WakeItem], _why: &str) -> bool {
        let mut replies = self.replies.lock().unwrap();
        let mine = |r: &Kept| items.iter().any(|i| i.key == r.key);
        for r in replies.iter_mut().filter(|r| mine(r)) {
            r.attempts += 1;
        }
        replies.retain(|r| !(mine(r) && r.attempts >= MAX_ATTEMPTS));
        replies.iter().any(mine)
    }
}

/// The reference's `APPROVAL_OVERDUE_MS`: a card in front of its chat this long is overdue.
pub const APPROVAL_OVERDUE_MS: u64 = 3 * 60_000;
/// The reference's `FAILED_CARD_GRACE_MS`: how long a failed manager turn waits for the manager's own report.
pub const FAILED_CARD_GRACE_MS: u64 = 10 * 60_000;

/// What a manager's turn end says, as the lifecycle's `TurnEnded` carries it.
pub struct TurnEnd<'a> {
    pub outcome: &'a Outcome,
    pub final_text: Option<&'a str>,
    pub error: Option<&'a str>,
    pub cancelled_by: Option<&'a str>,
    /// `TurnStop`: `message`, `subtype`, `at`.
    pub stop: Option<&'a Value>,
}

/// Whether a stop was the provider being busy, not the work failing (`isTransientStop`).
pub fn is_transient_stop(stop: Option<&Value>, error: Option<&str>) -> bool {
    static TRANSIENT: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"(?i)rate.?limit|overloaded|\b429\b|\b529\b|usage limit|too many requests").unwrap());
    TRANSIENT.is_match(&format!("{} {}", stop.and_then(|s| s["message"].as_str()).unwrap_or(""), error.unwrap_or("")))
}

/// What the tracker needs from PPM.
pub struct SignalDeps {
    /// The manager chat this session is, if it is one (`managerChats.forSession`), as the owner of its cards.
    pub manager_for: Arc<dyn Fn(&str) -> Option<CardOwner> + Send + Sync>,
    /// A chat that is not a manager, when its waiting cards are mirrored (`ordinaryChatFor`).
    pub chat_for: Arc<dyn Fn(&str) -> Option<CardOwner> + Send + Sync>,
    pub cards: Arc<dyn CardOps + Send + Sync>,
    /// The request of the card in front of a live chat now.
    pub showing: Arc<dyn Fn(&str) -> Option<String> + Send + Sync>,
    /// When a session tool's card gives up on its own (`collabApprovalBroker.expiresAt`).
    pub expires_at: Arc<dyn Fn(&str) -> Option<i64> + Send + Sync>,
    pub overdue_ms: u64,
    /// Later reminders for a card still unanswered, counted from when it was shown (`APPROVAL_OVERDUE_REPEATS_MS`).
    pub overdue_repeats_ms: Vec<u64>,
    /// The reports a manager chat made since a time (`reportsSince` over `REPORT_KINDS`).
    pub reports_since: Arc<dyn Fn(&str, i64) -> i64 + Send + Sync>,
    pub grace_ms: u64,
    /// The id a chat goes by now (`resolveMigratedSession`).
    pub canon: Canon,
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
    /// Whether the turn of this chat that is ending answers a reply the user gave on a card (`answersCardReply`).
    pub answers_card_reply: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    pub late_reply: Arc<dyn Fn(LateReply) + Send + Sync>,
}

struct Owed {
    assistant: String,
    skip: u32,
    at: i64,
}

/// The manager chats owing the Assistant an answer: manager id → who asked, turn ends to skip, when. A list kept in
/// insertion order, as the reference's `Map` is (setting a key already there keeps its place).
pub struct ManagerSignals {
    deps: SignalDeps,
    expected: Mutex<Vec<(String, Owed)>>,
    /// Who sent each chat's latest message (`schedule` makes an overdue card a scheduled turn's).
    origins: Mutex<HashMap<String, String>>,
    stopped: AtomicBool,
    /// Cards in front of a chat, each timed until it is overdue (`createApprovalOverdueTimers`).
    overdue: OverdueTimers,
}

/// The tracker's own `now`, timers on the runtime.
struct SignalsClock {
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    timers: TokioClock,
}
impl Clock for SignalsClock {
    fn now(&self) -> i64 {
        (self.now)()
    }
    fn set_timer(&self, f: crate::chat::approval_overdue::TimerFn, ms: u64) -> u64 {
        self.timers.set_timer(f, ms)
    }
    fn clear_timer(&self, handle: u64) {
        self.timers.clear_timer(handle);
    }
}

impl ManagerSignals {
    pub fn new(deps: SignalDeps) -> Arc<Self> {
        Arc::new_cyclic(|me: &std::sync::Weak<Self>| {
            let me = me.clone();
            let (delay, repeats) = (deps.overdue_ms, deps.overdue_repeats_ms.clone());
            let overdue = OverdueTimers::new(OverdueDeps {
                delay_ms: Arc::new(move || delay),
                repeats_ms: Arc::new(move || repeats.clone()),
                clock: Arc::new(SignalsClock { now: deps.now.clone(), timers: TokioClock::default() }),
                fire: Arc::new(move |session, request, shown_at, round| {
                    if let Some(me) = me.upgrade() {
                        me.overdue_fired(session, request, shown_at, round);
                    }
                }),
            });
            Self { deps, expected: Mutex::default(), origins: Mutex::default(), stopped: AtomicBool::new(false), overdue }
        })
    }

    /// Ends the timers still waiting; nothing is mirrored after this.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.expected.lock().unwrap().clear();
    }

    /// Where a waiting card of this chat goes: its manager's card, or the chat's own (`ownerOf`).
    fn owner_of(&self, session_id: &str) -> Option<CardOwner> {
        (self.deps.manager_for)(session_id).or_else(|| (self.deps.chat_for)(session_id))
    }

    /// The approval listeners of `manager-signals.ts`; a `TurnEnded` comes through `turn_ended`.
    pub fn on_lifecycle(self: &Arc<Self>, event: &Lifecycle) {
        if self.stopped.load(Ordering::SeqCst) {
            return;
        }
        let cards = &*self.deps.cards;
        match event {
            Lifecycle::UserMessage { session_id, origin, .. } => {
                // Looked up before the lock: `canon` reads the chats.
                let id = (self.deps.canon)(session_id);
                let mut origins = self.origins.lock().unwrap();
                if origins.len() > 1000 {
                    origins.clear();
                }
                origins.insert(id, origin.clone());
            }
            Lifecycle::ApprovalShown { session_id, request_id, card } => {
                let card = self.live_card(card);
                if !waiting_cards::promote_queued(&card, session_id, cards) {
                    if let Some(owner) = self.owner_of(session_id) {
                        cards.create(waiting_cards::mirror_card_input(&owner, &card, session_id, cards, Default::default()));
                    }
                }
                // A deferred script schedule offered off PPM holds nothing (the chat goes on), so it is never overdue.
                if !crate::collab::deferred::is_deferred_id(request_id) {
                    self.arm_overdue(session_id, request_id);
                }
            }
            Lifecycle::ApprovalQueued { session_id, card } => {
                waiting_cards::mirror_queued(self.owner_of(session_id).as_ref(), &self.live_card(card), session_id, cards);
            }
            Lifecycle::PpmOnlyCardShown { session_id, request_id, kind, title } => {
                waiting_cards::ppm_only_shown(self.owner_of(session_id).as_ref(), session_id, request_id, kind, title.as_deref(), cards);
                // A deferred card holds nothing: the chat goes on, so it is never overdue.
                if *kind != "review_in_ppm" {
                    self.arm_overdue(session_id, request_id);
                }
            }
            Lifecycle::McpSignInNeeded { session_id, servers } => {
                waiting_cards::raise_mcp_sign_in(self.owner_of(session_id).as_ref(), servers, cards);
            }
            Lifecycle::ApprovalResolved { session_id, request_id, approved, reason, by, .. } => {
                self.overdue.cancel(session_id, request_id);
                waiting_cards::resolved(session_id, request_id, *approved, reason, by.as_deref(), (self.deps.now)(), cards);
            }
            _ => {}
        }
    }

    /// The chat engine's card as listeners see it; a session tool's card carries when it gives up.
    fn live_card(&self, ev: &Value) -> Value {
        let mut card = waiting_cards::live_card(ev);
        if card["tool"] == "ppm:session_collab" {
            if let Some(at) = card["requestId"].as_str().and_then(|id| (self.deps.expires_at)(id)) {
                card["expiresAt"] = json!(at);
            }
        }
        card
    }

    /// Cards left in front of a chat for `overdue_ms`, and again at each later reminder: the mirror says since when, and
    /// Telegram rings each time.
    fn arm_overdue(&self, session_id: &str, request_id: &str) {
        self.overdue.arm(session_id, request_id);
    }

    /// A card's overdue time came (TS `overdueCards.fire`): told only while it is still the one in front of its chat. A
    /// schedule's turn counts as `scheduled`: nobody is at that chat.
    fn overdue_fired(&self, session: &str, request: &str, shown_at: i64, round: u32) {
        if self.stopped.load(Ordering::SeqCst) || (self.deps.showing)(session).as_deref() != Some(request) {
            return;
        }
        let id = (self.deps.canon)(session);
        let scheduled = self.origins.lock().unwrap().get(&id).is_some_and(|o| o == "schedule");
        log_info!(
            "assistant-cards",
            "session={session} card {request} unanswered for {}s{}{}",
            ((self.deps.now)() - shown_at) / 1000,
            if scheduled { " (scheduled turn)" } else { "" },
            if round > 0 { format!(" (reminder {})", round + 1) } else { String::new() }
        );
        waiting_cards::mark_overdue(session, request, shown_at, scheduled, round, &*self.deps.cards);
    }

    /// The Assistant messaged a manager and nothing claimed the answer: its next turn end is news (`expectReply`).
    pub fn expect_reply(&self, assistant_session_id: &str, manager_session_id: &str, queued: bool) {
        let now = (self.deps.now)();
        let key = (self.deps.canon)(manager_session_id);
        let mut expected = self.expected.lock().unwrap();
        expected.retain(|(_, e)| now - e.at <= EXPECT_TTL_MS);
        let owed = Owed { assistant: assistant_session_id.to_owned(), skip: u32::from(queued), at: now };
        match expected.iter_mut().find(|(k, _)| *k == key) {
            Some((_, e)) => *e = owed,
            None => expected.push((key, owed)),
        }
        if expected.len() > MAX_EXPECTED {
            expected.remove(0);
        }
    }

    /// A chat's turn ended (`onTurnEnded`): a late reply when the Assistant was owed one, and a `failed` card after the
    /// grace period when the turn failed and the manager did not report in between.
    pub fn turn_end(self: &Arc<Self>, session_id: &str, end: &TurnEnd) {
        let Some(manager) = (self.deps.manager_for)(session_id) else { return };
        let id = (self.deps.canon)(session_id);
        let owed = {
            let mut expected = self.expected.lock().unwrap();
            match expected.iter().position(|(k, _)| *k == id) {
                Some(pos) if expected[pos].1.skip > 0 => {
                    expected[pos].1.skip -= 1;
                    None
                }
                Some(pos) => Some(expected.remove(pos).1.assistant),
                None => None,
            }
        };
        if let Some(assistant) = owed {
            let text = end.final_text.map(str::trim).unwrap_or("");
            let answered_user = (self.deps.answers_card_reply)(&id);
            if *end.outcome == Outcome::Done && !text.is_empty() {
                if answered_user {
                    log_info!("assistant-cards", "session={id} the turn also answered the user's reply on a card; the Assistant is told not to repeat it");
                }
                (self.deps.late_reply)(LateReply {
                    assistant_session_id: assistant,
                    manager_session_id: id.clone(),
                    project: manager.project_name.clone(),
                    text: text.to_owned(),
                    at: (self.deps.now)(),
                    user_has_answer: answered_user,
                });
            }
        }
        if *end.outcome == Outcome::Done || end.cancelled_by.is_some() || is_transient_stop(end.stop, end.error)
            || end.stop.is_some_and(|stop|matches!(stop["subtype"].as_str(),Some("error_accounts_capped"|"error_startup_timeout"))) {
            return;
        }
        let ended_at = (self.deps.now)();
        let (title, detail) = end.stop.and_then(crate::notifications::chat_notify::describe_turn_stop).unwrap_or_else(|| ("Stopped by an error".into(), end.error.map(str::to_owned)));
        let body = [detail, if *end.outcome == Outcome::Failed { end.error.map(str::to_owned) } else { None }]
            .into_iter()
            .flatten()
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let card = waiting_cards::NewCard {
            kind: "failed",
            project_name: manager.project_name,
            project_key: manager.project_key,
            session_id: id.clone(),
            title: super::report_tools::clean_card_title(&title, "The manager chat stopped"),
            body: super::report_tools::clean_card_body(&body, 1000),
            payload: json!({"detected": true}),
        };
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        let (me, wait) = (Arc::downgrade(self), std::time::Duration::from_millis(self.deps.grace_ms));
        rt.spawn(async move {
            tokio::time::sleep(wait).await;
            let Some(me) = me.upgrade().filter(|m| !m.stopped.load(Ordering::SeqCst)) else { return };
            if (me.deps.reports_since)(&id, ended_at) > 0 {
                return;
            }
            me.deps.cards.create(card);
        });
    }

    #[cfg(test)]
    pub fn turn_ended(self: &Arc<Self>, session_id: &str, outcome: &Outcome, final_text: Option<&str>) {
        self.turn_end(session_id, &TurnEnd { outcome, final_text, error: None, cancelled_by: None, stop: None });
    }

    #[cfg(test)]
    pub fn expected_len(&self) -> usize {
        self.expected.lock().unwrap().len()
    }
}

static SIGNALS: RwLock<Option<Arc<ManagerSignals>>> = RwLock::new(None);

/// The Assistant's startup installs the tracker; `None` uninstalls it (`setManagerAskedHook`) and stops the old one.
pub fn install(signals: Option<Arc<ManagerSignals>>) {
    if let Some(old) = std::mem::replace(&mut *SIGNALS.write().unwrap(), signals) {
        old.stop();
    }
}

fn installed() -> Option<Arc<ManagerSignals>> {
    SIGNALS.read().unwrap().clone()
}

/// Chats a test says have no card owner (an unregistered project), so a card of theirs is mirrored nowhere.
#[cfg(test)]
pub(crate) static TEST_OWNERLESS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> = std::sync::LazyLock::new(Default::default);

/// Whether a card of this chat, waiting with no screen on it, is mirrored as a Waiting-on-you card: the chat belongs to a
/// registered project and is not one the Assistant leaves out. False while the Assistant's cards are not started.
#[cfg(not(test))]
pub fn has_card_owner(session_id: &str) -> bool {
    installed().is_some_and(|signals| signals.owner_of(session_id).is_some())
}

/// Under test the tracker other tests install and uninstall is not asked (it would make this answer depend on which test
/// ran last): a chat has an owner unless a test says otherwise.
#[cfg(test)]
pub fn has_card_owner(session_id: &str) -> bool {
    !TEST_OWNERLESS.lock().unwrap().contains(session_id)
}

/// `noteManagerAsked`: a no-op while the Assistant's cards are not started.
pub fn note_manager_asked(assistant_session_id: &str, manager_session_id: &str, queued: bool) {
    if let Some(s) = installed() {
        s.expect_reply(assistant_session_id, manager_session_id, queued);
    }
}

/// Called by the card follow-ups' lifecycle listener before its own tracker sees the turn end, as the reference starts
/// the manager signals before the follow-ups: the reply a turn answers is still known.
pub fn turn_ended(session_id: &str, end: &TurnEnd) {
    if let Some(s) = installed() {
        s.turn_end(session_id, end);
    }
}

/// Whether a `send_to_session` result leaves the manager's answer unclaimed, and whether its next turn end is someone
/// else's (`collab-send.ts`: `claimed`, `endedEarly`, `unwaited`). `None` when the answer is claimed.
pub fn unclaimed_send(delivered: &str, reply: Option<&Value>, taken: bool) -> Option<bool> {
    let claimed = reply.is_some_and(|r| r["replied"] == true || r["reason"] == "turn_ended_without_reply");
    if claimed {
        return None;
    }
    let ended_early = reply.is_some_and(|r| r["replied"] != true && (r["reason"] == "waiting_for_user" || r["reason"] == "interrupted"));
    let unwaited = reply.is_none() || (ended_early && !taken);
    Some(delivered == "queued" && unwaited)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rig {
        signals: Arc<ManagerSignals>,
        source: Arc<LateReplySource>,
        scheduled: Arc<Mutex<Vec<String>>>,
        answering: Arc<Mutex<bool>>,
    }

    fn rig() -> Rig {
        let scheduled = Arc::new(Mutex::new(vec![]));
        let seen = scheduled.clone();
        let canon: Canon = Arc::new(|id: &str| id.trim_start_matches("old-").to_owned());
        let source = LateReplySource::new(canon.clone(), Arc::new(move |id: &str| seen.lock().unwrap().push(id.to_owned())));
        let ans = Arc::new(Mutex::new(false));
        let ans2 = ans.clone();
        let add = source.clone();
        let signals = ManagerSignals::new(SignalDeps {
            manager_for: Arc::new(|id: &str| id.trim_start_matches("old-").starts_with("mgr").then(|| CardOwner {
                project_name: "app".into(), project_key: "/work/app".into(), session_id: id.trim_start_matches("old-").into(), chat: None, design: None,
            })),
            chat_for: Arc::new(|_| None),
            cards: Arc::new(waiting_cards::tests::Store::default()),
            showing: Arc::new(|_| None),
            expires_at: Arc::new(|_| None),
            overdue_ms: APPROVAL_OVERDUE_MS,
            overdue_repeats_ms: Vec::new(),
            reports_since: Arc::new(|_, _| 0),
            grace_ms: FAILED_CARD_GRACE_MS,
            canon,
            now: Arc::new(|| 1_000),
            answers_card_reply: Arc::new(move |_| *ans2.lock().unwrap()),
            late_reply: Arc::new(move |r| add.add(r)),
        });
        Rig { signals, source, scheduled, answering: ans }
    }

    #[test]
    fn an_unclaimed_answer_is_news_once() {
        let r = rig();
        r.signals.turn_ended("mgr1", &Outcome::Done, Some("not asked"));
        assert_eq!(r.source.size(), 0);
        r.signals.expect_reply("a1", "old-mgr1", false);
        r.signals.turn_ended("chat", &Outcome::Done, Some("not a manager"));
        assert_eq!(r.signals.expected_len(), 1);
        r.signals.turn_ended("mgr1", &Outcome::Done, Some("  done it  "));
        assert_eq!(r.signals.expected_len(), 0);
        let items = r.source.pending("old-a1");
        assert_eq!(items.len(), 1);
        let news = items[0].news.clone().unwrap();
        assert_eq!(news["kind"], "late_reply");
        assert_eq!((news["project"].as_str(), news["sessionId"].as_str(), news["text"].as_str()), (Some("app"), Some("mgr1"), Some("done it")));
        assert!(news.get("userHasAnswer").is_none());
        assert_eq!(*r.scheduled.lock().unwrap(), vec!["a1".to_owned()]);
        r.signals.turn_ended("mgr1", &Outcome::Done, Some("again"));
        assert_eq!(r.source.size(), 1);
        r.source.delivered("a1", &items, "");
        assert_eq!(r.source.size(), 0);
    }

    #[test]
    fn a_queued_message_skips_the_running_turn_and_a_failed_turn_says_nothing() {
        let r = rig();
        r.signals.expect_reply("a1", "mgr1", true);
        r.signals.turn_ended("mgr1", &Outcome::Done, Some("the running turn"));
        assert_eq!(r.source.size(), 0);
        assert_eq!(r.signals.expected_len(), 1);
        r.signals.turn_ended("mgr1", &Outcome::Failed, Some("partial"));
        assert_eq!((r.source.size(), r.signals.expected_len()), (0, 0));
        r.signals.expect_reply("a1", "mgr1", false);
        r.signals.turn_ended("mgr1", &Outcome::Done, Some("   "));
        assert_eq!((r.source.size(), r.signals.expected_len()), (0, 0));
    }

    #[test]
    fn the_user_already_has_the_answer_and_three_failures_give_up() {
        let r = rig();
        *r.answering.lock().unwrap() = true;
        r.signals.expect_reply("a1", "mgr1", false);
        r.signals.turn_ended("mgr1", &Outcome::Done, Some("x"));
        let items = r.source.pending("a1");
        assert_eq!(items[0].news.as_ref().unwrap()["userHasAnswer"], true);
        assert!(r.source.failed("a1", &items, "x"));
        assert!(r.source.failed("a1", &items, "x"));
        assert!(!r.source.failed("a1", &items, "x"));
        assert_eq!(r.source.size(), 0);
    }

    #[test]
    fn what_counts_as_claimed() {
        assert_eq!(unclaimed_send("started", None, false), Some(false));
        assert_eq!(unclaimed_send("queued", None, false), Some(true));
        assert_eq!(unclaimed_send("queued", Some(&json!({"replied": true})), false), None);
        assert_eq!(unclaimed_send("queued", Some(&json!({"replied": false, "reason": "turn_ended_without_reply"})), false), None);
        assert_eq!(unclaimed_send("queued", Some(&json!({"replied": false, "reason": "timeout"})), false), Some(false));
        assert_eq!(unclaimed_send("queued", Some(&json!({"replied": false, "reason": "interrupted"})), false), Some(true));
        assert_eq!(unclaimed_send("queued", Some(&json!({"replied": false, "reason": "waiting_for_user"})), true), Some(false));
    }

    // The queue holds its sources and the late-reply source schedules the queue: the link back must not keep a stopped
    // queue, the server it reaches and the replies still waiting alive.
    #[tokio::test]
    async fn a_stopped_queue_is_freed_with_its_late_replies() {
        use crate::assistant::wake::{tests::FakeControl, WakeDeps, WakeQueue};
        let queue = WakeQueue::new(WakeDeps::new(Arc::new(FakeControl::default()), Arc::new(|| 1_000)));
        let source = LateReplySource::for_queue(Arc::new(|id: &str| id.to_owned()), &queue);
        queue.add_source(source.clone());
        let (tx, rx) = tokio::sync::broadcast::channel(8);
        queue.start(rx);
        source.add(LateReply {
            assistant_session_id: "a1".into(),
            manager_session_id: "mgr1".into(),
            project: "app".into(),
            text: "still waiting".into(),
            at: 1_000,
            user_has_answer: false,
        });
        assert_eq!(source.size(), 1);
        let (weak_queue, weak_source) = (queue.downgrade(), Arc::downgrade(&source));
        drop(source);
        queue.stop();
        drop(queue);
        drop(tx);
        for _ in 0..50 {
            if weak_queue.upgrade().is_none() && weak_source.upgrade().is_none() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("queue freed: {}, source freed: {}", weak_queue.upgrade().is_none(), weak_source.upgrade().is_none());
    }

    /// Signals over an in-memory card store, with a short grace and a settable count of reports since the turn end.
    fn failed_rig(reports: Arc<Mutex<i64>>) -> (Arc<ManagerSignals>, Arc<waiting_cards::tests::Store>) {
        let store = Arc::new(waiting_cards::tests::Store::default());
        let signals = ManagerSignals::new(SignalDeps {
            manager_for: Arc::new(|id: &str| id.starts_with("mgr").then(|| CardOwner {
                project_name: "app".into(), project_key: "/work/app".into(), session_id: id.into(), chat: None, design: None,
            })),
            chat_for: Arc::new(|_| None),
            cards: store.clone(),
            showing: Arc::new(|_| None),
            expires_at: Arc::new(|_| None),
            overdue_ms: APPROVAL_OVERDUE_MS,
            overdue_repeats_ms: Vec::new(),
            reports_since: Arc::new(move |_, _| *reports.lock().unwrap()),
            grace_ms: 30,
            canon: Arc::new(|id: &str| id.to_owned()),
            now: Arc::new(|| 1_000),
            answers_card_reply: Arc::new(|_| false),
            late_reply: Arc::new(|_| {}),
        });
        (signals, store)
    }

    #[tokio::test]
    async fn a_failed_manager_turn_becomes_a_card_unless_stopped_busy_or_reported() {
        let reports = Arc::new(Mutex::new(0));
        let (signals, store) = failed_rig(reports.clone());
        let max_turns = json!({"message": "Reached maximum number of turns (40)", "subtype": "error_max_turns", "at": 1});
        let end = |outcome, error, cancelled_by, stop| TurnEnd { outcome, final_text: None, error, cancelled_by, stop };
        signals.turn_end("mgr1", &end(&Outcome::Failed, Some("Claude Code exited with code 1"), None, Some(&max_turns)));
        signals.turn_end("chat", &end(&Outcome::Failed, Some("boom"), None, None));
        signals.turn_end("mgr2", &end(&Outcome::Done, None, None, None));
        signals.turn_end("mgr3", &end(&Outcome::Stopped, None, Some("ws"), None));
        signals.turn_end("mgr4", &end(&Outcome::Failed, Some("API Error: 529 Overloaded"), None, None));
        signals.turn_end("mgr5", &end(&Outcome::Stopped, None, None, None));
        assert!(store.cards.lock().unwrap().is_empty(), "nothing before the grace ends");
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        let cards = store.cards.lock().unwrap().clone();
        let got: Vec<_> = cards.iter().map(|c| (c["sessionId"].as_str().unwrap(), c["kind"].as_str().unwrap(), c["title"].as_str().unwrap(), c["body"].as_str().unwrap())).collect();
        assert_eq!(got, [
            ("mgr1", "failed", "Stopped after 40 steps (Max Turns)", "That is the step limit for one message, set in Settings → AI Provider.\nClaude Code exited with code 1"),
            ("mgr5", "failed", "Stopped by an error", ""),
        ]);
        assert_eq!(cards[0]["payload"], json!({"detected": true}));

        *reports.lock().unwrap() = 1;
        signals.turn_end("mgr6", &end(&Outcome::Failed, Some("boom"), None, None));
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        assert_eq!(store.cards.lock().unwrap().len(), 2, "the manager reported in between");
        *reports.lock().unwrap() = 0;
        signals.turn_end("mgr7", &end(&Outcome::Failed, Some("boom"), None, None));
        signals.stop();
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        assert_eq!(store.cards.lock().unwrap().len(), 2, "a stopped tracker raises nothing");
    }

    #[tokio::test]
    async fn approval_events_reach_the_owner_and_an_unanswered_card_turns_overdue() {
        let store = Arc::new(waiting_cards::tests::Store::default());
        let showing = Arc::new(Mutex::new(Some("r1".to_owned())));
        let shown = showing.clone();
        let signals = ManagerSignals::new(SignalDeps {
            manager_for: Arc::new(|id: &str| id.starts_with("mgr").then(|| CardOwner {
                project_name: "app".into(), project_key: "/work/app".into(), session_id: id.into(), chat: None, design: None,
            })),
            chat_for: Arc::new(|id: &str| (id == "chat").then(|| CardOwner { session_id: id.into(), ..waiting_cards::tests::owner(true) })),
            cards: store.clone(),
            showing: Arc::new(move |_| shown.lock().unwrap().clone()),
            expires_at: Arc::new(|id: &str| (id == "c1").then_some(99)),
            overdue_ms: 30,
            overdue_repeats_ms: Vec::new(),
            reports_since: Arc::new(|_, _| 0),
            grace_ms: FAILED_CARD_GRACE_MS,
            canon: Arc::new(|id: &str| id.to_owned()),
            now: Arc::new(|| 1_000),
            answers_card_reply: Arc::new(|_| false),
            late_reply: Arc::new(|_| {}),
        });
        let bash = |id: &str| json!({"type": "approval_request", "requestId": id, "tool": "Bash", "input": {"command": "make"}});
        signals.on_lifecycle(&Lifecycle::UserMessage { session_id: "chat".into(), project_name: "p".into(), text: "x".into(), origin: "schedule".into(), trace_origin: None, image_count: 0 });
        signals.on_lifecycle(&Lifecycle::ApprovalShown { session_id: "chat".into(), request_id: "r1".into(), card: bash("r1") });
        signals.on_lifecycle(&Lifecycle::ApprovalQueued { session_id: "chat".into(), card: bash("r2") });
        signals.on_lifecycle(&Lifecycle::ApprovalShown { session_id: "mgr1".into(), request_id: "m1".into(), card: bash("m1") });
        signals.on_lifecycle(&Lifecycle::ApprovalShown { session_id: "other".into(), request_id: "o1".into(), card: bash("o1") });
        signals.on_lifecycle(&Lifecycle::PpmOnlyCardShown { session_id: "chat".into(), request_id: "v1".into(), kind: "vault", title: None });
        signals.on_lifecycle(&Lifecycle::ApprovalShown { session_id: "chat".into(), request_id: "c1".into(),
            card: json!({"requestId": "c1", "tool": "ppm:session_collab", "input": {"action": "send", "message": "hi"}}) });
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        let cards = store.cards.lock().unwrap().clone();
        let ids: Vec<_> = cards.iter().map(|c| (c["payload"]["requestId"].as_str().unwrap(), c["sessionId"].as_str().unwrap(), c["payload"]["chat"].is_object())).collect();
        assert_eq!(ids, [("r1", "chat", true), ("r2", "chat", true), ("m1", "mgr1", false), ("v1", "chat", true), ("c1", "chat", true)]);
        assert_eq!(cards[1]["payload"]["queued"], true);
        assert_eq!(cards[4]["payload"]["expiresAt"], 99);
        // Only the card still in front of its chat is overdue, marked as a scheduled turn's.
        assert_eq!((cards[0]["payload"]["waitingSince"].as_i64(), cards[0]["payload"]["scheduledTurn"].as_bool()), (Some(1_000), Some(true)));
        assert!(cards[2]["payload"]["waitingSince"].is_null() && cards[3]["payload"]["waitingSince"].is_null());
        signals.on_lifecycle(&Lifecycle::ApprovalShown { session_id: "chat".into(), request_id: "r2".into(), card: bash("r2") });
        assert!(store.cards.lock().unwrap()[1]["payload"].get("queued").is_none());
        assert_eq!(store.cards.lock().unwrap().len(), 5, "a promoted card is not mirrored twice");
        *showing.lock().unwrap() = None;
    }

    /// The overdue timer of a card (TS `createApprovalOverdueTimers` in `chat.ts`): told again at each later reminder while
    /// it stays in front of its chat, never once it is resolved, and never for a card no longer shown.
    #[tokio::test]
    async fn an_unanswered_card_is_reminded_again_and_a_resolved_one_never() {
        let store = Arc::new(waiting_cards::tests::Store::default());
        let showing: Arc<Mutex<HashMap<String, String>>> = Arc::default();
        let shown = showing.clone();
        let signals = ManagerSignals::new(SignalDeps {
            manager_for: Arc::new(|_| None),
            chat_for: Arc::new(|id: &str| Some(CardOwner { session_id: id.into(), ..waiting_cards::tests::owner(true) })),
            cards: store.clone(),
            showing: Arc::new(move |id| shown.lock().unwrap().get(id).cloned()),
            expires_at: Arc::new(|_| None),
            overdue_ms: 40,
            overdue_repeats_ms: vec![20, 40, 140],
            reports_since: Arc::new(|_, _| 0),
            grace_ms: FAILED_CARD_GRACE_MS,
            canon: Arc::new(|id: &str| id.to_owned()),
            now: Arc::new(|| 1_000),
            answers_card_reply: Arc::new(|_| false),
            late_reply: Arc::new(|_| {}),
        });
        let bash = |id: &str| json!({"type": "approval_request", "requestId": id, "tool": "Bash", "input": {"command": "make"}});
        for (chat, req) in [("a", "ra"), ("b", "rb"), ("c", "rc")] {
            showing.lock().unwrap().insert(chat.into(), req.into());
            signals.on_lifecycle(&Lifecycle::ApprovalShown { session_id: chat.into(), request_id: req.into(), card: bash(req) });
        }
        // Shown again (a device reconnected): still one timer.
        signals.on_lifecycle(&Lifecycle::ApprovalShown { session_id: "a".into(), request_id: "ra".into(), card: bash("ra") });
        // `b` is answered before its time; `c` leaves the screen without a resolution reaching the tracker.
        signals.on_lifecycle(&Lifecycle::ApprovalResolved {
            session_id: "b".into(), request_id: "rb".into(), approved: true, reason: "answered".into(), by: None, answers: None,
        });
        showing.lock().unwrap().remove("c");
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        let overdue: Vec<String> =
            store.changes.lock().unwrap().iter().filter(|(_, c)| *c == "overdue").map(|(id, _)| id.clone()).collect();
        assert_eq!(overdue, ["c1", "c1"], "the first wait, then the reminder at 140 ms; 20 and 40 are not after the first");
        let cards = store.cards.lock().unwrap().clone();
        assert_eq!(cards[0]["payload"]["overdueRound"], 1);
        assert!(cards[2]["payload"]["waitingSince"].is_null(), "a card no longer shown is never overdue");
        assert_eq!(signals.overdue.size(), 0);
    }
}
