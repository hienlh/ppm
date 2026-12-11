//! Reads the bot's updates and confirms each to Telegram only once it was handed on (`assistant-telegram-poller.ts`).
//!
//! Telegram forgets an update as soon as a poll asks past it, so the offset never passes an update still waiting (in
//! a debounce, behind a slow message of the same chat); while one waits Telegram keeps returning it, and the poll
//! sleeps briefly instead of spinning. The offset is saved after each change, so a restart neither runs a message
//! twice nor loses one that had not reached the Assistant. Updates handed on past a waiting one are saved too
//! (`Store::mark_handled`): the offset cannot pass them yet, so Telegram returns them after a restart, and they are
//! skipped then.
//!
//! Only one process may read a bot (`lease`, TS 5884e0be4). Telegram gives an unconfirmed update to every reader, so
//! two PPMs reading one bot — on 09/12/2026, two servers started side by side after a reboot — each ran every message,
//! and the user got two different answers. A poller without the lease does not poll; it asks again every few seconds
//! and takes over when the holder exits.
use super::{
    client::Client,
    state::{message_key_of, Store},
};
use crate::supervisor::process_lock::{self, HoldResult, ProcessLock};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::watch;

const WAIT_FOR_DELIVERY: Duration = Duration::from_millis(250);
const CONFLICT_RETRY: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_secs(3);
const MAX_RETRY_AFTER: Duration = Duration::from_secs(300);
/// How often a poller without the lease asks for it again.
pub const LEASE_RETRY: Duration = Duration::from_secs(5);
const LEASE_TAKEN: &str = "Another PPM on this machine is reading this bot's messages.";

/// The right to read one bot's updates, held by one process on this machine at a time. A process lock keyed by the
/// bot's id, not by database: two PPMs on `ppm-rs.db` and `ppm.dev.db` reading the same bot would answer every
/// message twice just the same. Released when the poller stops, and by the OS when the process dies, so the next
/// reader takes over within one retry.
pub struct ReadLease {
    path: PathBuf,
    lock: Mutex<Option<ProcessLock>>,
    holder: Mutex<Option<u32>>,
}

pub fn lease_path(home: &Path, bot_id: &str) -> PathBuf {
    let digits: String = bot_id.chars().filter(char::is_ascii_digit).collect();
    home.join(format!("telegram-bot-{digits}.lock"))
}

impl ReadLease {
    pub fn new(home: &Path, bot_id: &str) -> Self {
        Self { path: lease_path(home, bot_id), lock: Mutex::default(), holder: Mutex::default() }
    }
    /// Takes the lease, or finds it already taken by this poller. False while another holds it.
    fn hold(&self) -> bool {
        let mut lock = self.lock.lock().unwrap();
        if lock.is_some() {
            return true;
        }
        match process_lock::try_hold(&self.path) {
            HoldResult::Held(l) => {
                *lock = Some(l);
                *self.holder.lock().unwrap() = None;
                true
            }
            HoldResult::Busy { holder_pid } => {
                *self.holder.lock().unwrap() = holder_pid;
                false
            }
            // Cannot lock at all (no permission, odd folder): read as before rather than never.
            HoldResult::Error(_) => true,
        }
    }
    fn release(&self) {
        self.lock.lock().unwrap().take();
    }
    fn holder(&self) -> Option<u32> {
        *self.holder.lock().unwrap()
    }
}

/// How long to wait before polling again after Telegram refused or could not be reached.
pub fn retry_delay(error_code: Option<i64>, retry_after: Option<u64>) -> Duration {
    match retry_after {
        Some(s) if s > 0 => Duration::from_secs(s).min(MAX_RETRY_AFTER),
        _ if error_code == Some(409) => CONFLICT_RETRY,
        _ => RETRY,
    }
}

struct Book {
    seen: BTreeSet<i64>,
    undelivered: BTreeSet<i64>,
    /// The message each waiting update carries, remembered once it is handed on.
    message_keys: BTreeMap<i64, Option<String>>,
    next_offset: i64,
}

pub struct Poller {
    client: Arc<Client>,
    state: Store,
    dispatch: Arc<dyn Fn(Value) + Send + Sync>,
    book: Mutex<Book>,
    cancel: watch::Sender<bool>,
    /// Why the bot could not be read, for Settings; `None` while it is.
    last_error: Arc<Mutex<Option<String>>>,
    scale: fn(Duration) -> Duration,
    stopped_by_token: Arc<Mutex<bool>>,
    lease: Option<ReadLease>,
}

impl Poller {
    pub fn new(
        client: Arc<Client>,
        state: Store,
        dispatch: Arc<dyn Fn(Value) + Send + Sync>,
        scale: fn(Duration) -> Duration,
        lease: Option<ReadLease>,
    ) -> Arc<Self> {
        let next_offset = state.offset();
        Arc::new(Self {
            client,
            state,
            dispatch,
            book: Mutex::new(Book { seen: BTreeSet::new(), undelivered: BTreeSet::new(), message_keys: BTreeMap::new(), next_offset }),
            cancel: watch::channel(false).0,
            last_error: Arc::default(),
            scale,
            stopped_by_token: Arc::default(),
            lease,
        })
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_error.lock().unwrap().clone()
    }
    /// Telegram refused the token (401/404) and the loop ended.
    pub fn token_refused(&self) -> bool {
        *self.stopped_by_token.lock().unwrap()
    }
    #[cfg(test)]
    pub fn offset(&self) -> i64 {
        self.book.lock().unwrap().next_offset
    }

    pub fn start(self: &Arc<Self>, timeout_s: u64) -> tokio::task::JoinHandle<()> {
        let me = self.clone();
        tokio::spawn(async move { me.poll(timeout_s).await })
    }

    pub fn stop(&self) {
        self.cancel.send_replace(true);
        if let Some(lease) = &self.lease {
            lease.release();
        }
    }

    /// The update reached the Assistant or was answered: it may be confirmed.
    pub fn delivered(&self, update_id: i64) {
        // A stopped poller's state is stale: the bridge that replaced it reads and writes the same row, and a late
        // hand-off here would put this one's old offset back over it.
        if *self.cancel.borrow() {
            return;
        }
        let handed = {
            let mut b = self.book.lock().unwrap();
            b.undelivered.remove(&update_id).then(|| b.message_keys.remove(&update_id).flatten())
        };
        if let Some(key) = handed {
            self.state.mark_handled(update_id, key);
        }
        self.advance();
    }

    fn advance(&self) {
        let mut b = self.book.lock().unwrap();
        let waiting = b.undelivered.iter().next().copied();
        let max_seen = b.seen.iter().next_back().copied().unwrap_or(b.next_offset - 1);
        let next = waiting.unwrap_or_else(|| b.next_offset.max(max_seen + 1));
        if next != b.next_offset {
            b.next_offset = next;
            self.state.set_offset(next);
        }
        b.seen.retain(|id| *id >= next - 1);
    }

    async fn sleep(&self, d: Duration) {
        let mut rx = self.cancel.subscribe();
        tokio::select! { _ = tokio::time::sleep((self.scale)(d)) => {}, _ = rx.wait_for(|c| *c) => {} }
    }

    async fn poll(self: Arc<Self>, timeout_s: u64) {
        let mut rx = self.cancel.subscribe();
        let mut conflict_logged = false;
        let mut lease_logged = false;
        while !*rx.borrow() {
            if let Some(lease) = self.lease.as_ref().filter(|l| !l.hold()) {
                *self.last_error.lock().unwrap() = Some(LEASE_TAKEN.into());
                if !lease_logged {
                    let by = lease.holder().map(|p| format!(" (PID {p})")).unwrap_or_default();
                    log_warn!("telegram", "Not reading Telegram: another PPM{by} reads this bot; asking again every {} s", LEASE_RETRY.as_secs());
                }
                lease_logged = true;
                self.sleep(LEASE_RETRY).await;
                continue;
            }
            if lease_logged {
                log_info!("telegram", "Took over reading Telegram");
                lease_logged = false;
            }
            let (offset, waiting) = {
                let b = self.book.lock().unwrap();
                (b.next_offset, !b.undelivered.is_empty())
            };
            let res = tokio::select! {
                r = self.client.get_updates(offset, if waiting { 0 } else { timeout_s }) => r,
                _ = rx.wait_for(|c| *c) => return,
            };
            let updates = match res {
                Ok(v) => v,
                Err(f) => {
                    *self.last_error.lock().unwrap() =
                        Some(if f.error_code == Some(409) { "Another program is reading this bot's messages.".into() } else { f.description.clone() });
                    if matches!(f.error_code, Some(401) | Some(404)) {
                        log_error!("telegram", "Telegram refused the bot token ({}); stopped reading", f.error_code.unwrap());
                        *self.stopped_by_token.lock().unwrap() = true;
                        return;
                    }
                    if f.error_code != Some(409) || !conflict_logged {
                        log_warn!("telegram", "getUpdates failed: {} {}", f.error_code.map(|c| c.to_string()).unwrap_or("network".into()), f.description);
                    }
                    conflict_logged |= f.error_code == Some(409);
                    self.sleep(retry_delay(f.error_code, f.retry_after)).await;
                    continue;
                }
            };
            *self.last_error.lock().unwrap() = None;
            let mut fresh = 0;
            for update in updates.as_array().cloned().unwrap_or_default() {
                let Some(id) = update["update_id"].as_i64() else { continue };
                {
                    let mut b = self.book.lock().unwrap();
                    if id < b.next_offset || b.seen.contains(&id) {
                        continue;
                    }
                    b.seen.insert(id);
                    // Handed on before a restart (or under another update id): confirmed, never run again.
                    if self.state.was_handled(&update) {
                        continue;
                    }
                    b.undelivered.insert(id);
                    b.message_keys.insert(id, message_key_of(&update));
                }
                fresh += 1;
                (self.dispatch)(update);
            }
            self.advance();
            if fresh == 0 && !self.book.lock().unwrap().undelivered.is_empty() {
                self.sleep(WAIT_FOR_DELIVERY).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::client::fake::*;
    use super::super::state::{State, Store};
    use super::*;
    use serde_json::json;

    fn update(id: i64) -> Value {
        json!({"update_id":id,"message":{"text":"x"}})
    }
    fn poller(fake: &Arc<Fake>, got: &Arc<Mutex<Vec<i64>>>) -> (Arc<Poller>, Arc<Mutex<Vec<Value>>>) {
        poller_with(fake, got, State::default(), None)
    }
    fn poller_with(
        fake: &Arc<Fake>,
        got: &Arc<Mutex<Vec<i64>>>,
        initial: State,
        lease: Option<ReadLease>,
    ) -> (Arc<Poller>, Arc<Mutex<Vec<Value>>>) {
        let saved = Arc::new(Mutex::new(Vec::new()));
        let sink = saved.clone();
        let store = Store::new(initial, Arc::new(move |v| sink.lock().unwrap().push(v)));
        let log = got.clone();
        let p = Poller::new(Arc::new(client(fake)), store, Arc::new(move |u| log.lock().unwrap().push(u["update_id"].as_i64().unwrap())), |_| Duration::from_millis(1), lease);
        (p, saved)
    }
    fn message(id: i64, message_id: i64) -> Value {
        json!({"update_id":id,"message":{"message_id":message_id,"chat":{"id":42,"type":"private"},"date":0,"text":"Cho ticket 6920 lên prod sớm nha"}})
    }
    async fn until(mut f: impl FnMut() -> bool) {
        for _ in 0..400 {
            if f() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("timed out");
    }

    #[tokio::test]
    async fn the_offset_does_not_pass_an_update_still_waiting() {
        let fake = Fake::new();
        fake.script("getUpdates", Ok(json!({"ok":true,"result":[update(10), update(11)]})));
        let got = Arc::new(Mutex::new(Vec::new()));
        let (p, saved) = poller(&fake, &got);
        p.start(0);
        until(|| got.lock().unwrap().len() == 2).await;
        assert_eq!(p.offset(), 10, "neither is handed on yet");
        p.delivered(11);
        assert_eq!(p.offset(), 10, "10 still waits");
        p.delivered(10);
        assert_eq!(p.offset(), 12);
        assert_eq!(saved.lock().unwrap().last().unwrap()["offset"], 12);
        p.stop();
    }
    #[tokio::test]
    async fn an_update_returned_again_is_not_dispatched_twice() {
        let fake = Fake::new();
        for _ in 0..3 {
            fake.script("getUpdates", Ok(json!({"ok":true,"result":[update(10)]})));
        }
        let got = Arc::new(Mutex::new(Vec::new()));
        let (p, _) = poller(&fake, &got);
        p.start(0);
        until(|| fake.sent("getUpdates").len() >= 3).await;
        assert_eq!(*got.lock().unwrap(), [10]);
        p.stop();
    }
    #[tokio::test]
    async fn a_conflict_is_reported_and_retried_and_a_refused_token_stops_the_loop() {
        let fake = Fake::new();
        fake.script("getUpdates", refused(409, "Conflict: terminated by other getUpdates request"));
        let got = Arc::new(Mutex::new(Vec::new()));
        let (p, _) = poller(&fake, &got);
        p.start(0);
        until(|| p.last_error().is_some() || fake.sent("getUpdates").len() > 1).await;
        until(|| fake.sent("getUpdates").len() > 1).await;
        p.stop();
        let fake = Fake::new();
        fake.script("getUpdates", refused(401, "Unauthorized"));
        let (p, _) = poller(&fake, &got);
        let handle = p.start(0);
        handle.await.unwrap();
        assert!(p.token_refused());
        assert_eq!(p.last_error().as_deref(), Some("Unauthorized"));
        assert_eq!(fake.sent("getUpdates").len(), 1);
    }
    /// Each Telegram message reaches the Assistant once (TS 5884e0be4): on 09/12/2026 two PPMs read one bot after a
    /// reboot, Telegram handed the unconfirmed update to both, and the manager chat got two different orders.
    #[tokio::test]
    async fn with_the_lease_only_one_of_two_readers_reads_the_bot() {
        let home = tempfile::tempdir().unwrap();
        let (fa, fb) = (Fake::new(), Fake::new());
        for f in [&fa, &fb] {
            for _ in 0..3 {
                f.script("getUpdates", Ok(json!({"ok":true,"result":[message(10, 7)]})));
            }
        }
        let got = Arc::new(Mutex::new(Vec::new()));
        let (a, _) = poller_with(&fa, &got, State::default(), Some(ReadLease::new(home.path(), "1")));
        let (b, _) = poller_with(&fb, &got, State::default(), Some(ReadLease::new(home.path(), "1")));
        a.start(0);
        b.start(0);
        until(|| fa.sent("getUpdates").len() + fb.sent("getUpdates").len() >= 3).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(*got.lock().unwrap(), [10], "the message ran once");
        let errors = [a.last_error(), b.last_error()];
        assert!(errors.contains(&Some(LEASE_TAKEN.into())), "{errors:?}");
        assert!(fa.sent("getUpdates").is_empty() || fb.sent("getUpdates").is_empty(), "one reader never asked Telegram");
        a.stop();
        b.stop();
    }
    #[tokio::test]
    async fn a_reader_waiting_for_the_lease_takes_over_once_the_other_process_dies() {
        use crate::supervisor::process_lock::tests::{kill_hard, spawn_holder};
        let home = tempfile::tempdir().unwrap();
        let (other, status) = spawn_holder(&lease_path(home.path(), "bot1"));
        assert_eq!(status, "held");
        let fake = Fake::new();
        fake.script("getUpdates", Ok(json!({"ok":true,"result":[message(10, 7)]})));
        let got = Arc::new(Mutex::new(Vec::new()));
        let (p, _) = poller_with(&fake, &got, State::default(), Some(ReadLease::new(home.path(), "bot1")));
        p.start(0);
        until(|| p.last_error().as_deref() == Some(LEASE_TAKEN)).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(fake.sent("getUpdates").is_empty());
        kill_hard(other);
        until(|| got.lock().unwrap().len() == 1).await;
        assert_eq!(*got.lock().unwrap(), [10]);
        p.stop();
    }
    #[tokio::test]
    async fn after_a_restart_an_update_handed_on_past_one_still_waiting_is_not_run_again() {
        // Update 10 waits (its hand-off never comes); 11 is handed on. The offset cannot pass 10, so Telegram returns
        // both to the next reader.
        let fake = Fake::new();
        fake.script("getUpdates", Ok(json!({"ok":true,"result":[message(10, 7), message(11, 8)]})));
        let got = Arc::new(Mutex::new(Vec::new()));
        let (first, saved) = poller(&fake, &got);
        first.start(0);
        until(|| got.lock().unwrap().len() == 2).await;
        first.delivered(11);
        first.stop();
        let row = saved.lock().unwrap().last().unwrap().to_string();
        let restored = super::super::state::read(Some(&row), None);
        assert_eq!((restored.offset, restored.handled.clone()), (10, vec![11]));

        let fake = Fake::new();
        fake.script("getUpdates", Ok(json!({"ok":true,"result":[message(10, 7), message(11, 8)]})));
        let after = Arc::new(Mutex::new(Vec::new()));
        let (restarted, saved) = poller_with(&fake, &after, restored, None);
        restarted.start(0);
        until(|| after.lock().unwrap().len() == 1).await;
        restarted.delivered(10);
        assert_eq!(restarted.offset(), 12, "both confirmed to Telegram at last");
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(*after.lock().unwrap(), [10], "the handed-on one is not run again");
        let last = saved.lock().unwrap().last().unwrap().clone();
        assert_eq!(last["offset"], 12);
        assert!(last.get("handled").is_none());
        restarted.stop();
    }
    #[tokio::test]
    async fn a_stopped_poller_writes_no_stale_offset() {
        let fake = Fake::new();
        fake.script("getUpdates", Ok(json!({"ok":true,"result":[update(10)]})));
        let got = Arc::new(Mutex::new(Vec::new()));
        let (p, saved) = poller(&fake, &got);
        p.start(0);
        until(|| got.lock().unwrap().len() == 1).await;
        p.stop();
        let before = saved.lock().unwrap().len();
        p.delivered(10);
        assert_eq!(p.offset(), 10);
        assert_eq!(saved.lock().unwrap().len(), before, "nothing written over the bridge that replaced it");
    }
    #[test]
    fn waits_follow_telegrams_answer() {
        assert_eq!(retry_delay(Some(409), None), CONFLICT_RETRY);
        assert_eq!(retry_delay(None, None), RETRY);
        assert_eq!(retry_delay(Some(429), Some(7)), Duration::from_secs(7));
        assert_eq!(retry_delay(Some(429), Some(9999)), MAX_RETRY_AFTER);
    }
}
