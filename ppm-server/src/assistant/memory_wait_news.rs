//! The PPM Assistant's news about memory waits that last (the chat alerts decide which): one line each, for the main
//! Assistant session, carried by the wake queue like any other news — never urgent, so quiet hours hold it, and under
//! the hourly cap. Kept in memory; a restart drops what was not told yet, and a wait still going is told again by the
//! next server once it is due (`memory-wait-news-source.ts`).
//!
//! Lines arrive before the Assistant services may have started: until [`MemoryWaitNewsSource::bind`] names the main
//! session they are dropped, since there is nobody to tell.
use super::wake::{WakeItem, WakeSource};
use crate::tasks::child_alerts::alerts::MemoryWaitNews;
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
}

impl WakeSource for MemoryWaitNewsSource {
    fn name(&self) -> &'static str {
        "memory-waits"
    }
    fn sessions(&self) -> Vec<String> {
        match self.main() {
            Some((main, _)) if self.size() > 0 => vec![main],
            _ => vec![],
        }
    }
    fn pending(&self, session_id: &str) -> Vec<WakeItem> {
        let Some((main, binding)) = self.main() else { return vec![] };
        if (binding.canon)(session_id) != (binding.canon)(&main) {
            return vec![];
        }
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
                    news: Some(json!({"kind": "memory_wait", "key": n.key, "project": n.project_name, "sessionId": n.session_id, "at": n.at, "text": n.text})),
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
        }
    }

    fn bound(source: &MemoryWaitNewsSource, scheduled: Arc<Mutex<Vec<String>>>) {
        source.bind(Some(Binding {
            main_session: Arc::new(|| Some("assistant-main-1".into())),
            canon: Arc::new(|id| id.to_owned()),
            on_news: Arc::new(move |id| scheduled.lock().unwrap().push(id.to_owned())),
        }));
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
            Some(json!({"kind": "memory_wait", "key": line().key, "project": "demo", "sessionId": "child-chat-1", "at": AT, "text": line().text}))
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
