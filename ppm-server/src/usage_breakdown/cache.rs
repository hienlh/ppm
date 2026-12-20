//! One shared scan per (transcripts folder, window), kept for five minutes.
//!
//! A scan reads every transcript touched in the window, which for a week of long chats takes seconds to tens of seconds. It runs as
//! a detached task that stores its own result, so a caller that gives up (a tool timeout, a closed request) wastes nothing: the
//! scan finishes, is cached, and the next caller gets it. At most one scan per key is in flight; callers that arrive meanwhile wait
//! for it for a while, or are handed the previous result at once when there is one (marked stale) while the refresh runs.
use super::scan::{self, Scan};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant, SystemTime},
};
use tokio::sync::watch;

/// How long a finished scan answers as fresh.
const FRESH_FOR: Duration = Duration::from_secs(300);
/// How long a caller waits for a scan in flight; it is below the tool server's 60 second call limit.
const WAIT: Duration = Duration::from_secs(40);
const MAX_KEPT: usize = 8;

type Key = (PathBuf, u64);

#[derive(Default)]
struct Entry {
    done: Option<(Instant, Arc<Scan>)>,
    running: Option<watch::Receiver<Option<Arc<Scan>>>>,
}

fn entries() -> &'static Mutex<HashMap<Key, Entry>> {
    static ENTRIES: OnceLock<Mutex<HashMap<Key, Entry>>> = OnceLock::new();
    ENTRIES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// A scan and how it came to the caller.
pub(crate) struct Fetched {
    pub scan: Arc<Scan>,
    /// Seconds since the scan finished, when it was run for an earlier call; `None` when this call waited for it.
    pub age_s: Option<u64>,
    /// The scan is older than five minutes and a fresh one is running.
    pub stale: bool,
}

/// Starts the scan for `key` as a detached task and returns the channel its result arrives on. Called with the table locked, so
/// no second scan of the same key can start.
fn start(key: Key) -> watch::Receiver<Option<Arc<Scan>>> {
    let (tx, rx) = watch::channel(None);
    tokio::spawn(async move {
        let (root, hours) = (key.0.clone(), key.1);
        let cutoff_text = (chrono::Utc::now() - chrono::Duration::hours(hours as i64)).format("%Y-%m-%dT%H:%M:%S").to_string();
        let cutoff_time = SystemTime::now() - Duration::from_secs(hours * 3600);
        let found = tokio::task::spawn_blocking(move || scan::scan(&root, &cutoff_text, cutoff_time)).await.unwrap_or_default();
        let found = Arc::new(found);
        {
            let mut table = entries().lock().unwrap();
            let e = table.entry(key).or_default();
            e.done = Some((Instant::now(), found.clone()));
            e.running = None;
            // Past the cap, the oldest finished scans go; one in flight stays.
            while table.len() > MAX_KEPT {
                let oldest = table.iter().filter(|(_, e)| e.running.is_none()).min_by_key(|(_, e)| e.done.as_ref().map(|d| d.0)).map(|(k, _)| k.clone());
                match oldest {
                    Some(k) => table.remove(&k),
                    None => break,
                };
            }
        }
        let _ = tx.send(Some(found));
    });
    rx
}

async fn wait_for(mut rx: watch::Receiver<Option<Arc<Scan>>>) -> Option<Arc<Scan>> {
    loop {
        if let Some(found) = rx.borrow().clone() {
            return Some(found);
        }
        if rx.changed().await.is_err() {
            return rx.borrow().clone();
        }
    }
}

/// The scan for the last `hours` hours under `root`, from the cache when it is fresh. A refusal says the scan is still running.
pub(crate) async fn scanned(root: &Path, hours: u64) -> Result<Fetched, String> {
    let key = (root.to_owned(), hours);
    let rx = {
        let mut table = entries().lock().unwrap();
        let e = table.entry(key.clone()).or_default();
        let age = e.done.as_ref().map(|(at, found)| (at.elapsed(), found.clone()));
        if let Some((age, found)) = &age {
            if *age < FRESH_FOR {
                return Ok(Fetched { scan: found.clone(), age_s: Some(age.as_secs()), stale: false });
            }
        }
        if e.running.is_none() {
            e.running = Some(start(key));
        }
        // An older result is better than a wait: hand it over while the refresh runs.
        if let Some((age, found)) = age {
            return Ok(Fetched { scan: found, age_s: Some(age.as_secs()), stale: true });
        }
        e.running.clone().expect("a scan is running")
    };
    match tokio::time::timeout(WAIT, wait_for(rx)).await {
        Ok(Some(found)) => Ok(Fetched { scan: found, age_s: None, stale: false }),
        _ => Err("The scan of the transcripts is still running (it reads every transcript in the window once). Ask again in a minute: the result is kept for five minutes once it ends.".into()),
    }
}
