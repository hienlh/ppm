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
//! The rest of `manager-signals.ts` (cards mirroring other chats' approvals, the `failed` card after a manager turn
//! fails) is not ported here: `docs/p8-startup.md` → Gaps.
use super::{
    telegram::ports::Outcome,
    wake::{WakeItem, WakeSource},
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, RwLock};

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

impl WakeSource for LateReplySource {
    fn name(&self) -> &'static str {
        "late-replies"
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
        self.replies
            .lock()
            .unwrap()
            .iter()
            .filter(|r| (self.canon)(&r.reply.assistant_session_id) == id)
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

/// What the tracker needs from PPM.
pub struct SignalDeps {
    /// The project name of the manager chat this session is, if it is one (`managerChats.forSession`).
    pub manager_for: Arc<dyn Fn(&str) -> Option<String> + Send + Sync>,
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
}

impl ManagerSignals {
    pub fn new(deps: SignalDeps) -> Arc<Self> {
        Arc::new(Self { deps, expected: Mutex::default() })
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

    /// A chat's turn ended (`onTurnEnded`, the late-reply half).
    pub fn turn_ended(&self, session_id: &str, outcome: &Outcome, final_text: Option<&str>) {
        let Some(project) = (self.deps.manager_for)(session_id) else { return };
        let id = (self.deps.canon)(session_id);
        let assistant = {
            let mut expected = self.expected.lock().unwrap();
            let Some(pos) = expected.iter().position(|(k, _)| *k == id) else { return };
            if expected[pos].1.skip > 0 {
                expected[pos].1.skip -= 1;
                return;
            }
            expected.remove(pos).1.assistant
        };
        let text = final_text.map(str::trim).unwrap_or("");
        let answered_user = (self.deps.answers_card_reply)(&id);
        if *outcome == Outcome::Done && !text.is_empty() {
            if answered_user {
                eprintln!("[assistant-cards] session={id} the turn also answered the user's reply on a card; the Assistant is told not to repeat it");
            }
            (self.deps.late_reply)(LateReply {
                assistant_session_id: assistant,
                manager_session_id: id,
                project,
                text: text.to_owned(),
                at: (self.deps.now)(),
                user_has_answer: answered_user,
            });
        }
    }

    #[cfg(test)]
    pub fn expected_len(&self) -> usize {
        self.expected.lock().unwrap().len()
    }
}

static SIGNALS: RwLock<Option<Arc<ManagerSignals>>> = RwLock::new(None);

/// The Assistant's startup installs the tracker; `None` uninstalls it (`setManagerAskedHook`).
pub fn install(signals: Option<Arc<ManagerSignals>>) {
    *SIGNALS.write().unwrap() = signals;
}

fn installed() -> Option<Arc<ManagerSignals>> {
    SIGNALS.read().unwrap().clone()
}

/// `noteManagerAsked`: a no-op while the Assistant's cards are not started.
pub fn note_manager_asked(assistant_session_id: &str, manager_session_id: &str, queued: bool) {
    if let Some(s) = installed() {
        s.expect_reply(assistant_session_id, manager_session_id, queued);
    }
}

/// Called by the card follow-ups' lifecycle listener before its own tracker sees the turn end, as the reference starts
/// the manager signals before the follow-ups: the reply a turn answers is still known.
pub fn turn_ended(session_id: &str, outcome: &Outcome, final_text: Option<&str>) {
    if let Some(s) = installed() {
        s.turn_ended(session_id, outcome, final_text);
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
            manager_for: Arc::new(|id: &str| id.trim_start_matches("old-").starts_with("mgr").then(|| "app".to_owned())),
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
}
