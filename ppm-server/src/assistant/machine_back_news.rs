//! "A watched machine is back online" news for the PPM Assistant (ppm/404 P2). The live-state refresher
//! (`live_state.rs`) notices a machine that was offline for more than ten minutes and is online again, and adds one line
//! here; the wake queue delivers it to the main Assistant session, never urgent, so quiet hours and the hourly cap hold
//! it. Without it, an old "the Mac is out of battery" stayed the last word for hours after the Mac was back.
//!
//! One line per machine: a newer return replaces a line not told yet. Kept in memory; lines arriving before the
//! Assistant services bind a main session are dropped, since nobody would hear them.
use super::wake::{WakeItem, WakeSource};
use serde_json::json;
use std::sync::{Arc, LazyLock, Mutex};

const MAX_ATTEMPTS: u32 = 3;

#[derive(Clone)]
pub(crate) struct Binding {
    pub main_session: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    /// The id a session goes by now.
    pub canon: Arc<dyn Fn(&str) -> String + Send + Sync>,
    /// Called with the main session when news arrives, so the queue looks for it now.
    pub on_news: Arc<dyn Fn(&str) + Send + Sync>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MachineBack {
    /// The machine as the user listed it (lower-case key of the line).
    pub name: String,
    /// Tailscale's host name for it.
    pub host: Option<String>,
    pub at: i64,
    pub offline_ms: i64,
}

struct Pending {
    item: MachineBack,
    attempts: u32,
}

#[derive(Default)]
pub(crate) struct MachineBackNewsSource {
    binding: Mutex<Option<Binding>>,
    items: Mutex<Vec<Pending>>,
}

fn key(m: &MachineBack) -> String {
    format!("machine-back:{}:{}", m.name.to_ascii_lowercase(), m.at)
}

fn offline_text(ms: i64) -> String {
    let m = ms.max(0) / 60_000;
    match (m / 60, m % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) if h < 10 => format!("{h} h {m} min"),
        (h, _) if h < 48 => format!("{h} h"),
        (h, _) => format!("{} days", h / 24),
    }
}

/// "Hieren's MacBook Pro (hienlh-mbp) is reachable again after 8 h 25 min offline".
pub(crate) fn text(m: &MachineBack) -> String {
    let name = match &m.host {
        Some(h) if !h.eq_ignore_ascii_case(&m.name) => format!("{h} ({})", m.name),
        _ => m.name.clone(),
    };
    format!("{name} is reachable again after {} offline", offline_text(m.offline_ms))
}

impl MachineBackNewsSource {
    fn main(&self) -> Option<(String, Binding)> {
        let b = self.binding.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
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

    pub(crate) fn add(&self, m: MachineBack) {
        let Some((main, binding)) = self.main() else { return };
        {
            let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
            items.retain(|p| !p.item.name.eq_ignore_ascii_case(&m.name));
            items.push(Pending { item: m, attempts: 0 });
        }
        (binding.on_news)(&main);
    }

    pub(crate) fn size(&self) -> usize {
        self.items.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    fn remove(&self, gone: &[WakeItem]) {
        self.items.lock().unwrap_or_else(|e| e.into_inner()).retain(|p| !gone.iter().any(|g| g.key == key(&p.item)));
    }
}

impl WakeSource for MachineBackNewsSource {
    fn name(&self) -> &'static str {
        "machine-back"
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
            .map(|p| WakeItem {
                key: key(&p.item),
                at: p.item.at,
                urgent: false,
                cap_exempt: false,
                watch: None,
                news: Some(json!({"kind": "machine_back", "key": key(&p.item), "machine": p.item.name, "at": p.item.at, "text": text(&p.item)})),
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
        let tried_here = |p: &Pending| tried.iter().any(|t| t.key == key(&p.item));
        for p in items.iter_mut().filter(|p| tried_here(p)) {
            p.attempts += 1;
        }
        items.retain(|p| !(tried_here(p) && p.attempts >= MAX_ATTEMPTS));
        items.iter().any(tried_here)
    }
}

static SOURCE: LazyLock<Arc<MachineBackNewsSource>> = LazyLock::new(Default::default);

/// The process-wide source: the live-state refresher adds to it, the Assistant's startup binds and registers it.
pub(crate) fn source() -> Arc<MachineBackNewsSource> {
    SOURCE.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: i64 = 1_797_712_800_000; // 2026-12-19T20:40:00Z

    fn back(name: &str, at: i64, offline_ms: i64) -> MachineBack {
        MachineBack { name: name.into(), host: Some("Hieren's MacBook Pro".into()), at, offline_ms }
    }

    fn bound(source: &MachineBackNewsSource, scheduled: Arc<Mutex<Vec<String>>>) {
        source.bind(Some(Binding {
            main_session: Arc::new(|| Some("assistant-main-1".into())),
            canon: Arc::new(|id| id.to_owned()),
            on_news: Arc::new(move |id| scheduled.lock().unwrap().push(id.to_owned())),
        }));
    }

    #[test]
    fn a_machine_back_is_told_once_to_the_main_session_as_ordinary_news() {
        let source = MachineBackNewsSource::default();
        source.add(back("hienlh-mbp", AT, 30_300_000));
        assert_eq!(source.size(), 0, "dropped while nobody is bound");
        let scheduled = Arc::new(Mutex::new(Vec::new()));
        bound(&source, scheduled.clone());
        source.add(back("hienlh-mbp", AT, 30_300_000));
        assert_eq!(*scheduled.lock().unwrap(), vec!["assistant-main-1"]);
        assert!(source.pending("someone-else").is_empty());
        let items = source.pending("assistant-main-1");
        assert_eq!(items.len(), 1);
        assert!(!items[0].urgent, "quiet hours hold it");
        let news = items[0].news.as_ref().unwrap();
        assert_eq!(news["kind"], "machine_back");
        assert_eq!(news["text"], "Hieren's MacBook Pro (hienlh-mbp) is reachable again after 8 h 25 min offline");
        source.delivered("assistant-main-1", &items, "");
        assert_eq!(source.size(), 0);
    }

    #[test]
    fn a_newer_return_of_the_same_machine_replaces_a_line_not_told_yet() {
        let source = MachineBackNewsSource::default();
        bound(&source, Arc::default());
        source.add(back("hienlh-mbp", AT, 20 * 60_000));
        source.add(back("HIENLH-MBP", AT + 3_600_000, 15 * 60_000));
        let items = source.pending("assistant-main-1");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].at, AT + 3_600_000);
    }

    #[test]
    fn gives_up_after_three_failed_turns() {
        let source = MachineBackNewsSource::default();
        bound(&source, Arc::default());
        source.add(back("hienlh-mbp", AT, 20 * 60_000));
        let items = source.pending("assistant-main-1");
        assert!(source.failed("assistant-main-1", &items, "x"));
        assert!(source.failed("assistant-main-1", &items, "x"));
        assert!(!source.failed("assistant-main-1", &items, "x"));
        assert_eq!(source.size(), 0);
    }
}
