//! The Assistant's settings-save bus (`onAssistantSettingsSaved` in the reference): every save of the `assistant` row —
//! the pane's `PUT`, a settings tool's write (which goes through that route) and the new-features answer — tells the
//! listeners the settings before and after, so what depends on them is recomputed at once.
//!
//! Listeners run on the saving thread, after the commit, and must not wait for the database: hand the work to a
//! channel or a task. One that panics does not stop the others or undo the save.
use serde_json::Value;
use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{Arc, Mutex},
};

pub(crate) type Listener = Arc<dyn Fn(&Value, &Value) + Send + Sync>;

#[derive(Clone, Default)]
pub(crate) struct SaveBus(Arc<Mutex<Vec<(u64, Listener)>>>);

/// Unsubscribes when dropped.
pub(crate) struct Subscription {
    bus: SaveBus,
    id: u64,
}
impl Drop for Subscription {
    fn drop(&mut self) {
        self.bus.0.lock().unwrap().retain(|(id, _)| *id != self.id);
    }
}

impl SaveBus {
    pub(crate) fn subscribe(&self, listener: impl Fn(&Value, &Value) + Send + Sync + 'static) -> Subscription {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.0.lock().unwrap().push((id, Arc::new(listener)));
        Subscription { bus: self.clone(), id }
    }
    /// Tells every listener about one save. A save that changed nothing is not news.
    pub(crate) fn notify(&self, before: &Value, after: &Value) {
        if before == after {
            return;
        }
        let listeners: Vec<Listener> = self.0.lock().unwrap().iter().map(|(_, l)| l.clone()).collect();
        for listener in listeners {
            let _ = catch_unwind(AssertUnwindSafe(|| listener(before, after)));
        }
    }
}

/// Whether the settings say Full mode.
pub(crate) fn full_mode(settings: &Value) -> bool {
    settings["permission_mode"] == "full"
}
/// What the Assistant may do on its own: acting on its own, which Full includes.
pub(crate) fn act_on_own(settings: &Value) -> bool {
    settings["act_on_own"] == true || full_mode(settings)
}

/// Whether a save changed what an Assistant subprocess fixes when it starts: Edit/Write being offered (acting on its
/// own, which Full includes) and the mode section of its instructions. Everything else about the mode is read per call.
pub(crate) fn startup_permissions_changed(before: &Value, after: &Value) -> bool {
    let fixed = |s: &Value| (act_on_own(s), full_mode(s));
    fixed(before) != fixed(after)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn listeners_hear_a_real_change_once_and_stop_when_dropped() {
        let bus = SaveBus::default();
        let heard = Arc::new(AtomicUsize::new(0));
        let sub = {
            let heard = heard.clone();
            bus.subscribe(move |before, after| {
                assert_ne!(before, after);
                heard.fetch_add(1, Ordering::SeqCst);
            })
        };
        bus.notify(&json!({"a":1}), &json!({"a":1}));
        assert_eq!(heard.load(Ordering::SeqCst), 0, "an unchanged save is no news");
        bus.notify(&json!({"a":1}), &json!({"a":2}));
        assert_eq!(heard.load(Ordering::SeqCst), 1);
        drop(sub);
        bus.notify(&json!({"a":2}), &json!({"a":3}));
        assert_eq!(heard.load(Ordering::SeqCst), 1, "a dropped subscription hears nothing");
    }

    #[test]
    fn a_panicking_listener_does_not_stop_the_next_one() {
        let bus = SaveBus::default();
        let _bad = bus.subscribe(|_, _| panic!("a listener's own problem"));
        let heard = Arc::new(AtomicUsize::new(0));
        let counter = heard.clone();
        let _good = bus.subscribe(move |_, _| {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        bus.notify(&json!({}), &json!({"x":1}));
        assert_eq!(heard.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn only_a_change_to_the_startup_switches_restarts_a_chat() {
        let s = |mode: Option<&str>, own: bool| {
            let mut v = json!({"act_on_own":own});
            if let Some(m) = mode {
                v["permission_mode"] = json!(m);
            }
            v
        };
        assert!(!startup_permissions_changed(&s(None, false), &s(Some("ask"), false)));
        assert!(startup_permissions_changed(&s(None, false), &s(Some("full"), false)));
        // Full already includes acting on its own, so turning that off under Full changes nothing a subprocess fixed.
        assert!(!startup_permissions_changed(&s(Some("full"), true), &s(Some("full"), false)));
        assert!(startup_permissions_changed(&s(Some("full"), false), &s(Some("ask"), false)));
        assert!(startup_permissions_changed(&s(None, false), &s(None, true)));
        assert!(!startup_permissions_changed(&json!({"digest":{"time":"06:00"}}), &json!({"digest":{"time":"07:00"}})));
    }
}
