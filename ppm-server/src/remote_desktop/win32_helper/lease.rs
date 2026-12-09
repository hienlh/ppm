//! When the virtual display PPM turned on is turned off again (`virtual-display-lease.ts`).
//!
//! The driver listens on a pipe anyone may write to, so the device must not stay on longer than a
//! Remote Desktop session needs it:
//! - PPM only ever turns off a display it turned on itself (a marker file records that);
//! - turned on but no session starts within `IDLE_MS` → off;
//! - every session holds the lease while it runs; when the last one closes → off after `GRACE_MS`;
//! - PPM starts and finds the marker (it died mid-session) → off.
//!
//! "Off" is a request: the helper refuses while the display is the only screen of a session signed
//! in at the PC. The marker then stays, and PPM asks again every `RETRY_MS` while no session holds it.

use super::ps_text::parse_json;
use super::service::{HelperRunResult, HelperService};
use futures_util::future::BoxFuture;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub(crate) const IDLE_MS: u64 = 2 * 60_000;
pub(crate) const GRACE_MS: u64 = 30_000;
pub(crate) const RETRY_MS: u64 = 10 * 60_000;

pub(crate) trait LeaseDeps: Send + Sync {
    fn run(&self, action: &'static str) -> BoxFuture<'static, HelperRunResult>;
    /// The answer to a `run` that came back pending, whenever it lands (None if never).
    fn late_answer(&self, action: &'static str) -> BoxFuture<'static, Option<HelperRunResult>>;
    /// Give the display that just came on a usable size (Windows starts it at 800x600).
    fn set_mode(&self) -> BoxFuture<'static, ()>;
    fn read_marker(&self) -> bool;
    fn write_marker(&self, on: bool);
    fn set_timer(&self, id: u64, fire: Box<dyn FnOnce() + Send>, ms: u64);
    fn clear_timer(&self, id: u64);
}

/// The real dependencies: the helper's tasks, the marker in PPM's folder, tokio timers.
pub(crate) struct RealLeaseDeps {
    pub helper: Arc<HelperService>,
    timers: Arc<Mutex<HashMap<u64, tokio::task::AbortHandle>>>,
}

impl RealLeaseDeps {
    pub(crate) fn new(helper: Arc<HelperService>) -> Self {
        Self { helper, timers: Arc::default() }
    }
    #[cfg(test)]
    pub(crate) fn live_timers(&self) -> usize {
        self.timers.lock().unwrap().len()
    }
    fn marker_path(&self) -> String {
        self.helper.paths().staging_dir.join("virtual-display-on.json").to_string_lossy().into_owned()
    }
}

impl LeaseDeps for RealLeaseDeps {
    fn run(&self, action: &'static str) -> BoxFuture<'static, HelperRunResult> {
        let helper = self.helper.clone();
        Box::pin(async move { helper.run_action(action).await })
    }
    fn late_answer(&self, action: &'static str) -> BoxFuture<'static, Option<HelperRunResult>> {
        self.helper.late_answer(action)
    }
    // The device takes a moment to appear after the task enables it, so a few short tries.
    fn set_mode(&self) -> BoxFuture<'static, ()> {
        Box::pin(async {
            // Off Windows there is no display to size (TS still spends its six tries failing).
            if !cfg!(windows) {
                return;
            }
            for _ in 0..6 {
                if tokio::task::spawn_blocking(super::display_mode::apply_virtual_display_mode).await.unwrap_or(false) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        })
    }
    fn read_marker(&self) -> bool {
        parse_json(self.helper.sys().read_text(&self.marker_path()).as_deref())
            .is_some_and(|m| m.get("on") == Some(&serde_json::Value::Bool(true)))
    }
    fn write_marker(&self, on: bool) {
        let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let text = serde_json::json!({ "on": on, "at": at }).to_string();
        if let Err(e) = self.helper.sys().write_text(&self.marker_path(), &text) {
            log_warn!("remote-desktop", "could not write the virtual display marker: {e}");
        }
    }
    fn set_timer(&self, id: u64, fire: Box<dyn FnOnce() + Send>, ms: u64) {
        let timers = self.timers.clone();
        // The map stays locked across the spawn, so a timer that fires at once still finds its entry.
        let mut held = self.timers.lock().unwrap();
        let task = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            timers.lock().unwrap().remove(&id);
            fire();
        });
        held.insert(id, task.abort_handle());
    }
    fn clear_timer(&self, id: u64) {
        if let Some(t) = self.timers.lock().unwrap().remove(&id) {
            t.abort();
        }
    }
}

#[derive(Default)]
struct Inner {
    holders: u32,
    timer: Option<u64>,
}

pub(crate) struct VirtualDisplayLease {
    deps: Arc<dyn LeaseDeps>,
    inner: Mutex<Inner>,
    next_timer: AtomicU64,
}

impl VirtualDisplayLease {
    pub(crate) fn new(deps: Arc<dyn LeaseDeps>) -> Arc<Self> {
        Arc::new(Self { deps, inner: Mutex::default(), next_timer: AtomicU64::new(1) })
    }

    /// Turn the display on for a session about to start.
    ///
    /// Its own task, so a request dropped while the helper is still answering cannot leave a display
    /// on with no marker, no idle clock and no late watch.
    pub(crate) async fn turn_on(self: &Arc<Self>) -> HelperRunResult {
        let me = self.clone();
        let run = tokio::spawn(async move { me.turn_on_now().await });
        run.await.unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()))
    }

    async fn turn_on_now(self: &Arc<Self>) -> HelperRunResult {
        let result = self.deps.run("DisplayOn").await;
        if result.ok {
            self.adopt().await;
        } else if result.pending {
            // The helper may still turn it on after the request stopped waiting (measured: 27 s). PPM
            // must then still record that it did, or it never turns the display off again.
            let me = self.clone();
            let late = self.deps.late_answer("DisplayOn");
            tokio::spawn(async move {
                if late.await.is_some_and(|l| l.ok) {
                    log_info!("remote-desktop", "virtual display came on after the request stopped waiting");
                    me.adopt().await;
                }
            });
        }
        result
    }

    /// The display is on because PPM asked: remember that, size it, and start the idle clock.
    async fn adopt(self: &Arc<Self>) {
        self.deps.write_marker(true);
        self.deps.set_mode().await;
        if self.inner.lock().unwrap().holders == 0 {
            self.schedule(IDLE_MS, "no session is using it");
        }
    }

    /// A remote-desktop session started.
    pub(crate) fn acquire(&self) {
        self.inner.lock().unwrap().holders += 1;
        self.cancel();
    }

    /// A remote-desktop session ended.
    pub(crate) fn release(self: &Arc<Self>) {
        let holders = {
            let mut inner = self.inner.lock().unwrap();
            inner.holders = inner.holders.saturating_sub(1);
            inner.holders
        };
        if holders == 0 && self.deps.read_marker() {
            self.schedule(GRACE_MS, "no session is using it");
        }
    }

    /// PPM just started: a marker left behind means a display PPM turned on outlived it.
    pub(crate) async fn sweep_on_startup(self: &Arc<Self>) {
        if self.deps.read_marker() {
            self.turn_off("left on by a previous run").await;
        }
    }

    fn schedule(self: &Arc<Self>, ms: u64, why: &'static str) {
        self.cancel();
        let id = self.next_timer.fetch_add(1, Ordering::SeqCst);
        self.inner.lock().unwrap().timer = Some(id);
        let me = self.clone();
        self.deps.set_timer(
            id,
            Box::new(move || {
                {
                    let mut inner = me.inner.lock().unwrap();
                    if inner.timer != Some(id) {
                        return; // cancelled as it fired
                    }
                    inner.timer = None;
                }
                tokio::spawn(async move { me.turn_off(why).await });
            }),
            ms,
        );
    }

    fn cancel(&self) {
        let timer = self.inner.lock().unwrap().timer.take();
        if let Some(id) = timer {
            self.deps.clear_timer(id);
        }
    }

    fn turn_off(self: &Arc<Self>, why: &'static str) -> BoxFuture<'static, ()> {
        let me = self.clone();
        Box::pin(async move {
            if me.inner.lock().unwrap().holders > 0 || !me.deps.read_marker() {
                return;
            }
            let result = me.deps.run("DisplayOff").await;
            log_info!("remote-desktop", "virtual display off ({why}): ok={} {}", result.ok, result.message);
            if result.ok {
                me.deps.write_marker(false);
                return;
            }
            // Refused (or failed): keep the marker, so a restart tries too, and ask again later unless a
            // session took the lease in the meantime.
            if me.inner.lock().unwrap().holders == 0 {
                me.schedule(RETRY_MS, "kept on earlier; trying again");
            }
        })
    }
}
