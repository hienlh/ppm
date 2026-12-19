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
use crate::tasks::child_alerts::alerts::{memory_wait_news_text, MemoryWaitNews};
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
    /// Whether this chat still waits for free memory now.
    pub still_waiting: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    /// The machine's free memory now, in MB (`None` when it cannot be read).
    pub free_mb: Arc<dyn Fn() -> Option<i64> + Send + Sync>,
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

    /// Drops the lines about chats that no longer wait: there is nothing left to tell about them.
    fn prune(&self, binding: &Binding) {
        self.items.lock().unwrap_or_else(|e| e.into_inner()).retain(|p| (binding.still_waiting)(&p.news.session_id));
    }
}

impl WakeSource for MemoryWaitNewsSource {
    fn name(&self) -> &'static str {
        "memory-waits"
    }
    fn sessions(&self) -> Vec<String> {
        let Some((main, binding)) = self.main() else { return vec![] };
        self.prune(&binding);
        if self.size() > 0 { vec![main] } else { vec![] }
    }
    fn pending(&self, session_id: &str) -> Vec<WakeItem> {
        let Some((main, binding)) = self.main() else { return vec![] };
        if (binding.canon)(session_id) != (binding.canon)(&main) {
            return vec![];
        }
        self.prune(&binding);
        let (now, free) = ((binding.now)(), (binding.free_mb)());
        self.items
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|p| {
                let n = &p.news;
                WakeItem {
                    key: n.key.clone(),
                    at: n.at,
                    urgent: false,
                    cap_exempt: false,
                    watch: None,
                    news: Some(json!({"kind": "memory_wait", "key": n.key, "project": n.project_name, "sessionId": n.session_id, "at": n.at, "text": memory_wait_news_text(n, now, free)})),
                }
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

    /// Delivered an hour after it was noticed, with 10.8 GB free by then (11059 MB).
    const DELIVERED: i64 = AT + 60 * 60_000;
    const DELIVERED_TEXT: &str = "Chat \"Build\" (child-chat-1): still waiting for free memory (memory_wait) after 90 min. It asked for 12 GB free before its heavy job: that is the chat's own safety gate, not the machine running out of memory; 10.8 GB are free as this news is delivered";

    fn bound_with(source: &MemoryWaitNewsSource, scheduled: Arc<Mutex<Vec<String>>>, waiting: Arc<Mutex<bool>>) {
        source.bind(Some(Binding {
            main_session: Arc::new(|| Some("assistant-main-1".into())),
            canon: Arc::new(|id| id.to_owned()),
            on_news: Arc::new(move |id| scheduled.lock().unwrap().push(id.to_owned())),
            still_waiting: Arc::new(move |_| *waiting.lock().unwrap()),
            free_mb: Arc::new(|| Some(11_059)),
            now: Arc::new(|| DELIVERED),
        }));
    }

    fn bound(source: &MemoryWaitNewsSource, scheduled: Arc<Mutex<Vec<String>>>) {
        bound_with(source, scheduled, Arc::new(Mutex::new(true)));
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
        let waiting = Arc::new(Mutex::new(true));
        bound_with(&source, Arc::default(), waiting.clone());
        source.add(vec![line()]);
        assert_eq!(source.sessions(), vec!["assistant-main-1"]);
        *waiting.lock().unwrap() = false;
        assert!(source.sessions().is_empty());
        assert!(source.pending("assistant-main-1").is_empty());
        assert_eq!(source.size(), 0);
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
