//! The PPM Assistant's news about memory waits that last (TS `memory-wait-news-source.ts`; the handed-off work checker's
//! chat alerts decide which): one line each, for the main Assistant session, carried by the wake queue like any other
//! news — never urgent, so quiet hours hold it, and under the hourly cap. Kept in memory; a restart drops what was not
//! told yet, and a wait still going is told again by the next server once it is due.
//!
//! Lines arrive before the Assistant hub may have started: until [`bind`] names the main session they are dropped, since
//! there is nobody to tell.
use super::wake::{WakeItem, WakeSource};
use crate::tasks::child_check::chat_alerts::MemoryWaitNews;
use serde_json::json;
use std::collections::HashSet;
use std::sync::{Arc, LazyLock, Mutex};

const MAX_PENDING: usize = 50;
const MAX_ATTEMPTS: u32 = 3;

/// Who to tell and how to ring.
#[derive(Clone)]
pub struct Binding {
    pub main_session: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    /// Called with the main session when news arrives, so the queue looks for it now.
    pub on_news: Arc<dyn Fn(&str) + Send + Sync>,
    /// The id a session goes by now.
    pub canon: Arc<dyn Fn(&str) -> String + Send + Sync>,
}

struct Pending {
    news: MemoryWaitNews,
    attempts: u32,
}

#[derive(Default)]
pub struct MemoryWaitNewsSource {
    binding: Mutex<Option<Binding>>,
    items: Mutex<Vec<Pending>>,
}

impl MemoryWaitNewsSource {
    fn binding(&self) -> Option<Binding> {
        self.binding.lock().unwrap().clone()
    }
    fn main(&self) -> Option<String> {
        self.binding().and_then(|b| (b.main_session)())
    }
    pub fn bind(&self, b: Option<Binding>) {
        let none = b.is_none();
        *self.binding.lock().unwrap() = b;
        if none {
            self.items.lock().unwrap().clear();
        }
    }
    pub(crate) fn add(&self, news: Vec<MemoryWaitNews>) {
        let Some(assistant) = self.main() else { return };
        if news.is_empty() {
            return;
        }
        {
            let mut items = self.items.lock().unwrap();
            let known: HashSet<String> = items.iter().map(|i| i.news.key.clone()).collect();
            for n in news {
                if !known.contains(&n.key) {
                    items.push(Pending { news: n, attempts: 0 });
                }
            }
            if items.len() > MAX_PENDING {
                let extra = items.len() - MAX_PENDING;
                items.drain(..extra);
            }
        }
        if let Some(b) = self.binding() {
            (b.on_news)(&assistant);
        }
    }
    pub fn size(&self) -> usize {
        self.items.lock().unwrap().len()
    }
    fn remove(&self, gone: &[WakeItem]) {
        let keys: HashSet<&str> = gone.iter().map(|i| i.key.as_str()).collect();
        self.items.lock().unwrap().retain(|i| !keys.contains(i.news.key.as_str()));
    }
}

impl WakeSource for MemoryWaitNewsSource {
    fn name(&self) -> &'static str {
        "memory-waits"
    }
    fn sessions(&self) -> Vec<String> {
        match self.main() {
            Some(a) if !self.items.lock().unwrap().is_empty() => vec![a],
            _ => vec![],
        }
    }
    fn pending(&self, session_id: &str) -> Vec<WakeItem> {
        let (Some(b), Some(assistant)) = (self.binding(), self.main()) else { return vec![] };
        if (b.canon)(session_id) != (b.canon)(&assistant) {
            return vec![];
        }
        self.items
            .lock()
            .unwrap()
            .iter()
            .map(|p| {
                let n = &p.news;
                WakeItem {
                    key: n.key.clone(),
                    at: n.at,
                    urgent: false,
                    cap_exempt: false,
                    watch: None,
                    news: Some(json!({"kind":"memory_wait","key":n.key,"project":n.project_name,"sessionId":n.session_id,"at":n.at,"text":n.text})),
                }
            })
            .collect()
    }
    fn delivered(&self, _session_id: &str, items: &[WakeItem], _text: &str) {
        self.remove(items);
    }
    fn ended(&self, _session_id: &str, items: &[WakeItem], _by: &str) {
        self.remove(items);
    }
    fn failed(&self, _session_id: &str, tried: &[WakeItem], _why: &str) -> bool {
        let keys: HashSet<&str> = tried.iter().map(|i| i.key.as_str()).collect();
        let mut items = self.items.lock().unwrap();
        for p in items.iter_mut() {
            if keys.contains(p.news.key.as_str()) {
                p.attempts += 1;
            }
        }
        items.retain(|p| !(keys.contains(p.news.key.as_str()) && p.attempts >= MAX_ATTEMPTS));
        items.iter().any(|p| keys.contains(p.news.key.as_str()))
    }
}

/// The process-wide source: the checker adds to it, the Assistant's startup binds and registers it.
pub static SOURCE: LazyLock<Arc<MemoryWaitNewsSource>> = LazyLock::new(Arc::default);

/// Lines from the checker; dropped while no main session is bound.
pub(crate) fn add(news: Vec<MemoryWaitNews>) {
    SOURCE.add(news);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn news(key: &str) -> MemoryWaitNews {
        MemoryWaitNews { key: key.into(), session_id: "child-1".into(), project_name: "demo".into(), text: format!("Chat child-1: {key}"), at: 1_000 }
    }

    fn bound(src: &MemoryWaitNewsSource, rang: Arc<Mutex<Vec<String>>>) {
        src.bind(Some(Binding {
            main_session: Arc::new(|| Some("assistant-1".into())),
            on_news: Arc::new(move |id| rang.lock().unwrap().push(id.to_owned())),
            canon: Arc::new(|id| if id == "old-assistant" { "assistant-1".into() } else { id.to_owned() }),
        }));
    }

    /// `memory-wait-news-source.test.ts`: dropped while unbound; once bound, one item per key for the main session only,
    /// never urgent, and the queue is rung.
    #[test]
    fn news_waits_for_a_main_session_and_goes_to_it_alone() {
        let src = MemoryWaitNewsSource::default();
        src.add(vec![news("a")]);
        assert_eq!(src.size(), 0);
        let rang = Arc::new(Mutex::new(vec![]));
        bound(&src, rang.clone());
        // A key already waiting is not added again (the reference checks the waiting items, not the batch).
        src.add(vec![news("a"), news("b")]);
        src.add(vec![news("a")]);
        assert_eq!(src.size(), 2);
        assert_eq!(*rang.lock().unwrap(), ["assistant-1", "assistant-1"]);
        assert_eq!(src.sessions(), ["assistant-1"]);
        let items = src.pending("old-assistant");
        assert_eq!(items.len(), 2);
        assert!(!items[0].urgent && !items[0].cap_exempt);
        assert_eq!(items[0].news.as_ref().unwrap()["kind"], "memory_wait");
        assert_eq!(items[0].news.as_ref().unwrap()["text"], "Chat child-1: a");
        assert!(src.pending("someone-else").is_empty());
        src.delivered("assistant-1", &items[..1], "");
        assert_eq!(src.size(), 1);
        src.bind(None);
        assert_eq!(src.size(), 0);
    }

    #[test]
    fn a_line_that_keeps_failing_is_dropped_after_three_attempts() {
        let src = MemoryWaitNewsSource::default();
        bound(&src, Arc::default());
        src.add(vec![news("a")]);
        let items = src.pending("assistant-1");
        assert!(src.failed("assistant-1", &items, "x"));
        assert!(src.failed("assistant-1", &items, "x"));
        assert!(!src.failed("assistant-1", &items, "x"));
        assert_eq!(src.size(), 0);
    }

    #[test]
    fn at_most_fifty_lines_wait_the_oldest_going_first() {
        let src = MemoryWaitNewsSource::default();
        bound(&src, Arc::default());
        src.add((0..55).map(|i| news(&format!("k{i}"))).collect());
        assert_eq!(src.size(), MAX_PENDING);
        assert_eq!(src.pending("assistant-1")[0].key, "k5");
    }
}
