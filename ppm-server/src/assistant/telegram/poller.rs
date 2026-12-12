//! Reads the bot's updates and confirms each to Telegram only once it was handed on (`assistant-telegram-poller.ts`).
//!
//! Telegram forgets an update as soon as a poll asks past it, so the offset never passes an update still waiting (in
//! a debounce, behind a slow message of the same chat); while one waits Telegram keeps returning it, and the poll
//! sleeps briefly instead of spinning. The offset is saved after each change, so a restart neither runs a message
//! twice nor loses one that had not reached the Assistant. Updates handed on past a waiting one are saved too
//! (`Store::mark_handled`): the offset cannot pass them yet, so Telegram returns them after a restart, and they are
//! skipped then.
//!
//! Only one process may read a bot (`read_lease`). A poller without the lease does not poll; it asks again every few
//! seconds and takes over when the holder exits.
use super::{
    client::Client,
    read_lease::ReadLease,
    state::{message_key_of, Store},
};
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap},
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
    message_keys: HashMap<i64, Option<String>>,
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
    lease: Option<Arc<ReadLease>>,
}

impl Poller {
    pub fn new(client: Arc<Client>, state: Store, dispatch: Arc<dyn Fn(Value) + Send + Sync>, scale: fn(Duration) -> Duration) -> Arc<Self> {
        Self::with_lease(client, state, dispatch, scale, None)
    }

    pub fn with_lease(
        client: Arc<Client>,
        state: Store,
        dispatch: Arc<dyn Fn(Value) + Send + Sync>,
        scale: fn(Duration) -> Duration,
        lease: Option<Arc<ReadLease>>,
    ) -> Arc<Self> {
        let next_offset = state.offset();
        Arc::new(Self {
            client,
            state,
            dispatch,
            book: Mutex::new(Book { seen: BTreeSet::new(), undelivered: BTreeSet::new(), message_keys: HashMap::new(), next_offset }),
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
            self.state.mark_handled(update_id, key.as_deref());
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
                *self.last_error.lock().unwrap() = Some("Another PPM on this machine is reading this bot's messages.".into());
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
        let saved = Arc::new(Mutex::new(Vec::new()));
        let sink = saved.clone();
        let store = Store::new(State::default(), Arc::new(move |v| sink.lock().unwrap().push(v)));
        let log = got.clone();
        let p = Poller::new(Arc::new(client(fake)), store, Arc::new(move |u| log.lock().unwrap().push(u["update_id"].as_i64().unwrap())), |_| Duration::from_millis(1));
        (p, saved)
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
    fn message(id: i64, chat: i64, message_id: i64) -> Value {
        json!({"update_id":id,"message":{"chat":{"id":chat},"message_id":message_id,"text":"x"}})
    }

    /// `poller-update-once.test.ts`: an update handed on past one still waiting is saved, so after a restart (when
    /// Telegram returns it again, the offset not having passed it) it is skipped; so is the same message under
    /// another update id.
    #[tokio::test]
    async fn an_update_handed_on_before_a_restart_is_not_run_again() {
        let fake = Fake::new();
        fake.script("getUpdates", Ok(json!({"ok":true,"result":[message(10, 5, 100), message(11, 5, 101)]})));
        let got = Arc::new(Mutex::new(Vec::new()));
        let (p, saved) = poller(&fake, &got);
        p.start(0);
        until(|| got.lock().unwrap().len() == 2).await;
        p.delivered(11);
        p.stop();
        assert_eq!(p.offset(), 10, "10 still waits, so Telegram will return 11 too");
        let row = saved.lock().unwrap().last().unwrap().clone();
        assert_eq!(row["handled"], json!([11]));

        // The restart: the same row, and Telegram returns both again, plus 11's message under a new update id.
        let fake = Fake::new();
        fake.script("getUpdates", Ok(json!({"ok":true,"result":[message(10, 5, 100), message(11, 5, 101), message(12, 5, 101)]})));
        let got = Arc::new(Mutex::new(Vec::new()));
        let log = got.clone();
        let store = Store::new(super::super::state::read(Some(&row.to_string()), None), Arc::new(|_| {}));
        let p = Poller::new(Arc::new(client(&fake)), store, Arc::new(move |u| log.lock().unwrap().push(u["update_id"].as_i64().unwrap())), |_| Duration::from_millis(1));
        p.start(0);
        until(|| fake.sent("getUpdates").len() >= 2).await;
        assert_eq!(*got.lock().unwrap(), [10], "only the one never handed on runs");
        p.stop();
    }

    /// A poller without the bot's read lease does not poll: another PPM on this machine reads that bot.
    #[tokio::test]
    async fn a_poller_without_the_lease_does_not_read_the_bot() {
        let dir = tempfile::tempdir().unwrap();
        let holder = super::super::read_lease::ReadLease::new(dir.path(), "7");
        assert!(holder.hold());
        let fake = Fake::new();
        fake.script("getUpdates", Ok(json!({"ok":true,"result":[update(10)]})));
        let got = Arc::new(Mutex::new(Vec::new()));
        let log = got.clone();
        let store = Store::new(State::default(), Arc::new(|_| {}));
        let lease = Some(Arc::new(super::super::read_lease::ReadLease::new(dir.path(), "7")));
        let p = Poller::with_lease(Arc::new(client(&fake)), store, Arc::new(move |u| log.lock().unwrap().push(u["update_id"].as_i64().unwrap())), |_| Duration::from_millis(1), lease);
        p.start(0);
        until(|| p.last_error().is_some()).await;
        assert_eq!(p.last_error().as_deref(), Some("Another PPM on this machine is reading this bot's messages."));
        assert!(fake.sent("getUpdates").is_empty());
        holder.release();
        until(|| got.lock().unwrap().len() == 1).await;
        p.stop();
    }

    #[test]
    fn waits_follow_telegrams_answer() {
        assert_eq!(retry_delay(Some(409), None), CONFLICT_RETRY);
        assert_eq!(retry_delay(None, None), RETRY);
        assert_eq!(retry_delay(Some(429), Some(7)), Duration::from_secs(7));
        assert_eq!(retry_delay(Some(429), Some(9999)), MAX_RETRY_AFTER);
    }
}
