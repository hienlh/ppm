//! The PPM Assistant's news about memory waits that last (the chat alerts decide which): one line each, for the main
//! Assistant session, carried by the wake queue like any other news — never urgent, so quiet hours hold it, and under
//! the hourly cap. Kept in memory; a restart drops what was not told yet, and a wait still going is told again by the
//! next server once it is due (`memory-wait-news-source.ts`).
//!
//! Lines arrive before the Assistant services may have started: until [`MemoryWaitNewsSource::bind`] names the main
//! session they are dropped, since there is nobody to tell.
//!
//! A line is measured again when it is handed to a turn (ppm/404): a wait that ended meanwhile is dropped, and the free
//! memory is read then, worded as the chat's own gate. Quiet hours and the hourly cap can hold news for an hour, and a
//! frozen "7.5 GB free now" read an hour later made the Assistant tell the user the machine was out of memory.
use super::wake::{WakeItem, WakeSource};
use crate::tasks::child_alerts::alerts::{memory_wait_news_text, LiveWait, MemoryWaitNews};
use std::collections::{HashMap, HashSet};
use serde_json::json;
use std::sync::{Arc, LazyLock, Mutex};

const MAX_PENDING: usize = 50;
const MAX_ATTEMPTS: u32 = 3;

/// Where the news goes once the Assistant services run.
#[derive(Clone)]
pub(crate) struct Binding {
    pub main_session: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    /// The id a session goes by now.
    pub canon: Arc<dyn Fn(&str) -> String + Send + Sync>,
    /// Called with the main session when news arrives, so the queue looks for it now.
    pub on_news: Arc<dyn Fn(&str) + Send + Sync>,
    /// What this chat's wait asks for now, or `None` when it no longer waits.
    pub live_wait: Arc<dyn Fn(&str) -> Option<LiveWait> + Send + Sync>,
    /// The machine's free commit now, in MB (`None` when it cannot be read).
    pub free_mb: Arc<dyn Fn() -> Option<i64> + Send + Sync>,
    /// Whether that much free commit is below the memory guard's warning floor: the machine itself is short.
    pub machine_low: Arc<dyn Fn(i64) -> bool + Send + Sync>,
    /// The clock, in ms.
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
}

struct Pending {
    news: MemoryWaitNews,
    attempts: u32,
}

#[derive(Default)]
pub(crate) struct MemoryWaitNewsSource {
    binding: Mutex<Option<Binding>>,
    items: Mutex<Vec<Pending>>,
}

impl MemoryWaitNewsSource {
    fn binding(&self) -> Option<Binding> {
        self.binding.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn main(&self) -> Option<(String, Binding)> {
        let b = self.binding()?;
        let main = (b.main_session)()?;
        Some((main, b))
    }

    /// Names (or, with `None`, forgets) where the news goes; unbinding drops what was waiting.
    pub(crate) fn bind(&self, binding: Option<Binding>) {
        let unbound = binding.is_none();
        *self.binding.lock().unwrap_or_else(|e| e.into_inner()) = binding;
        if unbound {
            self.items.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
    }

    pub(crate) fn add(&self, news: Vec<MemoryWaitNews>) {
        let Some((main, binding)) = self.main() else { return };
        if news.is_empty() {
            return;
        }
        {
            let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
            for n in news {
                if !items.iter().any(|p| p.news.key == n.key) {
                    items.push(Pending { news: n, attempts: 0 });
                }
            }
            if items.len() > MAX_PENDING {
                let extra = items.len() - MAX_PENDING;
                items.drain(..extra);
            }
        }
        (binding.on_news)(&main);
    }

    pub(crate) fn size(&self) -> usize {
        self.items.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    fn remove(&self, gone: &[WakeItem]) {
        self.items.lock().unwrap_or_else(|e| e.into_inner()).retain(|p| !gone.iter().any(|g| g.key == p.news.key));
    }

    /// Reads each pending chat's live wait (with the items lock released: the lookup takes other locks), drops the
    /// lines of chats that no longer wait, and keeps only the newest line per chat, since one line is told per chat.
    /// A line added while the lookups ran was not looked up: it is kept for the next pass, never dropped unread.
    fn prune(&self, binding: &Binding) -> HashMap<String, LiveWait> {
        let (looked_up, ids): (HashSet<String>, Vec<String>) = {
            let items = self.items.lock().unwrap_or_else(|e| e.into_inner());
            let mut ids: Vec<String> = items.iter().map(|p| p.news.session_id.clone()).collect();
            ids.sort();
            ids.dedup();
            (items.iter().map(|p| p.news.key.clone()).collect(), ids)
        };
        let live: HashMap<String, LiveWait> = ids.into_iter().filter_map(|id| (binding.live_wait)(&id).map(|w| (id, w))).collect();
        let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        items.retain(|p| !looked_up.contains(&p.news.key) || live.contains_key(&p.news.session_id));
        let mut newest: HashMap<String, (i64, String)> = HashMap::new();
        for p in items.iter() {
            let e = newest.entry(p.news.session_id.clone()).or_insert((p.news.at, p.news.key.clone()));
            if p.news.at >= e.0 {
                *e = (p.news.at, p.news.key.clone());
            }
        }
        items.retain(|p| newest.get(&p.news.session_id).is_some_and(|(_, k)| *k == p.news.key));
        live
    }
}

impl WakeSource for MemoryWaitNewsSource {
    fn name(&self) -> &'static str {
        "memory-waits"
    }
    fn sessions(&self) -> Vec<String> {
        let Some((main, binding)) = self.main() else { return vec![] };
        let _ = self.prune(&binding);
        if self.size() > 0 { vec![main] } else { vec![] }
    }
    fn pending(&self, session_id: &str) -> Vec<WakeItem> {
        let Some((main, binding)) = self.main() else { return vec![] };
        if (binding.canon)(session_id) != (binding.canon)(&main) {
            return vec![];
        }
        let live = self.prune(&binding);
        let (now, free) = ((binding.now)(), (binding.free_mb)());
        let low = free.is_some_and(|mb| (binding.machine_low)(mb));
        let pending: Vec<MemoryWaitNews> = self.items.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|p| p.news.clone()).collect();
        pending
            .into_iter()
            .filter_map(|n| {
                let w = live.get(&n.session_id)?;
                let text = memory_wait_news_text(&n, w, now, free, low);
                Some(WakeItem {
                    key: n.key.clone(),
                    at: n.at,
                    urgent: false,
                    cap_exempt: false,
                    watch: None,
                    news: Some(json!({"kind": "memory_wait", "key": n.key, "project": n.project_name, "sessionId": n.session_id, "at": n.at, "text": text})),
                })
            })
            .collect()
    }
    fn delivered(&self, _: &str, items: &[WakeItem], _: &str) {
        self.remove(items);
    }
    fn ended(&self, _: &str, items: &[WakeItem], _: &str) {
        self.remove(items);
    }
    fn failed(&self, _: &str, tried: &[WakeItem], _: &str) -> bool {
        let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        let tried_here = |p: &Pending| tried.iter().any(|t| t.key == p.news.key);
        for p in items.iter_mut().filter(|p| tried_here(p)) {
            p.attempts += 1;
        }
        items.retain(|p| !(tried_here(p) && p.attempts >= MAX_ATTEMPTS));
        items.iter().any(tried_here)
    }
}

static SOURCE: LazyLock<Arc<MemoryWaitNewsSource>> = LazyLock::new(Default::default);

/// The process-wide source: the chat alerts add to it, the Assistant's startup binds and registers it.
pub(crate) fn source() -> Arc<MemoryWaitNewsSource> {
    SOURCE.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: i64 = 1_796_837_400_000; // 2026-12-09T17:30:00Z

    fn line() -> MemoryWaitNews {
        MemoryWaitNews {
            key: "memwait:child-chat-1:1:1".into(),
            session_id: "child-chat-1".into(),
            project_name: "demo".into(),
            text: "Chat \"Build\" (child-chat-1): waiting for free memory (memory_wait) for 30 min: needs 12 GB free, 7.5 GB free now".into(),
            at: AT,
            chat: "\"Build\" (child-chat-1)".into(),
            needs_gb: "12".into(),
            since: AT - 30 * 60_000,
            note: String::new(),
        }
    }

    /// Delivered an hour after it was noticed, with 10.8 GB free commit by then (11059 MB), above the warning floor.
    const DELIVERED: i64 = AT + 60 * 60_000;
    const HEAD: &str = "Chat \"Build\" (child-chat-1): still waiting for free memory (memory_wait) after 90 min. It asked for 12 GB of free commit before its heavy job: that is the chat's own gate";
    const DELIVERED_TEXT: &str = "Chat \"Build\" (child-chat-1): still waiting for free memory (memory_wait) after 90 min. It asked for 12 GB of free commit before its heavy job: that is the chat's own gate; the machine is not short of memory: 10.8 GB free commit (what the gate measures) as this news is delivered";

    /// The state a test sets: whether the chat still waits (and for how much), and the machine's free commit.
    #[derive(Clone)]
    struct World {
        needs: Arc<Mutex<Option<String>>>,
        free: Arc<Mutex<Option<i64>>>,
    }

    fn world() -> World {
        World { needs: Arc::new(Mutex::new(Some("12".into()))), free: Arc::new(Mutex::new(Some(11_059))) }
    }

    fn bound_with(source: &MemoryWaitNewsSource, scheduled: Arc<Mutex<Vec<String>>>, w: World) {
        let (needs, free) = (w.needs.clone(), w.free.clone());
        source.bind(Some(Binding {
            main_session: Arc::new(|| Some("assistant-main-1".into())),
            canon: Arc::new(|id| id.to_owned()),
            on_news: Arc::new(move |id| scheduled.lock().unwrap().push(id.to_owned())),
            live_wait: Arc::new(move |_| needs.lock().unwrap().clone().map(|n| LiveWait { needs_gb: n, note: String::new() })),
            free_mb: Arc::new(move || *free.lock().unwrap()),
            // The memory guard's warning floor in these tests: 6 GB.
            machine_low: Arc::new(|mb| mb < 6 * 1024),
            now: Arc::new(|| DELIVERED),
        }));
    }

    fn bound(source: &MemoryWaitNewsSource, scheduled: Arc<Mutex<Vec<String>>>) {
        bound_with(source, scheduled, world());
    }

    fn text_of(item: &WakeItem) -> String {
        item.news.as_ref().unwrap()["text"].as_str().unwrap().to_owned()
    }

    #[test]
    fn is_dropped_while_no_assistant_session_is_bound_then_queued_for_the_main_session_once() {
        let source = MemoryWaitNewsSource::default();
        source.add(vec![line()]);
        assert_eq!(source.size(), 0);
        let scheduled = Arc::new(Mutex::new(Vec::new()));
        bound(&source, scheduled.clone());
        source.add(vec![line()]);
        source.add(vec![line()]);
        assert_eq!(*scheduled.lock().unwrap(), vec!["assistant-main-1", "assistant-main-1"]);
        assert_eq!(source.sessions(), vec!["assistant-main-1"]);
        assert!(source.pending("someone-else-1").is_empty());
        let items = source.pending("assistant-main-1");
        assert_eq!(items.len(), 1);
        assert!(!items[0].urgent);
        assert_eq!(
            items[0].news,
            Some(json!({"kind": "memory_wait", "key": line().key, "project": "demo", "sessionId": "child-chat-1", "at": AT, "text": DELIVERED_TEXT}))
        );
        source.delivered("assistant-main-1", &items, "");
        assert_eq!(source.size(), 0);
        assert!(source.sessions().is_empty());
    }

    #[test]
    fn gives_up_a_line_after_three_failed_turns() {
        let source = MemoryWaitNewsSource::default();
        bound(&source, Arc::default());
        source.add(vec![line()]);
        let items = source.pending("assistant-main-1");
        assert!(source.failed("assistant-main-1", &items, "x"));
        assert!(source.failed("assistant-main-1", &items, "x"));
        assert!(!source.failed("assistant-main-1", &items, "x"));
        assert_eq!(source.size(), 0);
    }

    /// ppm/404: a wait that ended before the news could be told is dropped, and no turn is opened for it.
    #[test]
    fn a_wait_that_ended_before_delivery_is_not_told() {
        let source = MemoryWaitNewsSource::default();
        let w = world();
        bound_with(&source, Arc::default(), w.clone());
        source.add(vec![line()]);
        assert_eq!(source.sessions(), vec!["assistant-main-1"]);
        *w.needs.lock().unwrap() = None;
        assert!(source.sessions().is_empty());
        assert!(source.pending("assistant-main-1").is_empty());
        assert_eq!(source.size(), 0);
    }

    /// A line added while the live waits are being looked up (the lookup runs without the items lock) was not looked
    /// up: it waits for the next pass instead of being dropped with the ended wait it raced.
    #[test]
    fn a_line_added_during_the_lookup_is_kept_for_the_next_pass() {
        let source = Arc::new(MemoryWaitNewsSource::default());
        let weak = Arc::downgrade(&source);
        let added = Arc::new(Mutex::new(false));
        let other = MemoryWaitNews { session_id: "child-chat-2".into(), key: "memory-wait:child-chat-2:1".into(), at: AT + 1, ..line() };
        let (added2, other2) = (added.clone(), other.clone());
        source.bind(Some(Binding {
            main_session: Arc::new(|| Some("assistant-main-1".into())),
            canon: Arc::new(|id| id.to_owned()),
            on_news: Arc::new(|_| {}),
            // child-chat-1's wait has ended; while it is looked up, child-chat-2 starts waiting and its line arrives.
            live_wait: Arc::new(move |id| {
                if id == "child-chat-1" && !std::mem::replace(&mut *added2.lock().unwrap(), true) {
                    if let Some(s) = weak.upgrade() {
                        s.add(vec![other2.clone()]);
                    }
                }
                (id == "child-chat-2").then(|| LiveWait { needs_gb: "12".into(), note: String::new() })
            }),
            free_mb: Arc::new(|| Some(11_059)),
            machine_low: Arc::new(|mb| mb < 6 * 1024),
            now: Arc::new(|| DELIVERED),
        }));
        source.add(vec![line()]);
        assert!(source.pending("assistant-main-1").is_empty(), "child-chat-1 ended; child-chat-2 was not looked up yet");
        assert_eq!(source.size(), 1, "the new line is kept");
        let items = source.pending("assistant-main-1");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].key, other.key);
        source.bind(None);
    }

    /// A real shortage is still said as one, and a reading that failed says so: the gate wording never hides either.
    #[test]
    fn a_low_machine_and_an_unreadable_one_are_said_as_they_are() {
        let source = MemoryWaitNewsSource::default();
        let w = world();
        bound_with(&source, Arc::default(), w.clone());
        source.add(vec![line()]);
        *w.free.lock().unwrap() = Some(3_174);
        assert_eq!(text_of(&source.pending("assistant-main-1")[0]), format!("{HEAD}; the machine is low on memory too: 3.1 GB free commit as this news is delivered"));
        *w.free.lock().unwrap() = None;
        assert_eq!(text_of(&source.pending("assistant-main-1")[0]), format!("{HEAD}; free memory could not be read just now"));
    }

    /// The gate is read from the live wait (a chain that asks again with another amount says the new one), and a chat
    /// with two lines pending (the first telling and the repeat) is told once, with the newest.
    #[test]
    fn the_live_gate_is_told_once_per_chat() {
        let source = MemoryWaitNewsSource::default();
        let w = world();
        bound_with(&source, Arc::default(), w.clone());
        let mut again = line();
        again.key = "memwait:child-chat-1:1:2".into();
        again.at = AT + 30 * 60_000;
        source.add(vec![line(), again.clone()]);
        *w.needs.lock().unwrap() = Some("16".into());
        let items = source.pending("assistant-main-1");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].key, again.key);
        assert!(text_of(&items[0]).contains("It asked for 16 GB of free commit"), "{}", text_of(&items[0]));
        assert_eq!(source.size(), 1);
    }

    #[test]
    fn unbinding_drops_what_was_waiting() {
        let source = MemoryWaitNewsSource::default();
        bound(&source, Arc::default());
        source.add(vec![line()]);
        source.bind(None);
        assert_eq!(source.size(), 0);
        assert!(source.sessions().is_empty());
    }
}
