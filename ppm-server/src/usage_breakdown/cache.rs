//! One shared scan per (transcripts folder, window), kept for five minutes.
//!
//! A scan reads every transcript touched in the window, which for a week of long chats takes seconds to tens of seconds. It runs as
//! a detached task that stores its own result, so a caller that gives up (a tool timeout, a closed request) wastes nothing: the
//! scan finishes, is cached, and the next caller gets it. At most one scan per key is in flight; callers that arrive meanwhile wait
//! for it for a while, or are handed the previous result at once while the refresh runs when that result is under 30 minutes old
//! (marked stale, with the time it was measured). A scan that panics is remembered as an error for a minute and is never cached as
//! an empty result.
use super::scan::{self, Scan};
use chrono::{DateTime, Utc};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant, SystemTime},
};
use tokio::sync::watch;

/// How long a finished scan answers as fresh.
const FRESH_FOR: Duration = Duration::from_secs(300);
/// The oldest result still handed over while a refresh runs; an older one is waited for instead.
const STALE_MAX: Duration = Duration::from_secs(30 * 60);
/// How long a failed scan answers with its error before another is tried.
const FAILED_FOR: Duration = Duration::from_secs(60);
/// How long a caller waits for a scan in flight; it is below the tool server's 60 second call limit.
const WAIT: Duration = Duration::from_secs(40);
const MAX_KEPT: usize = 8;

type Key = (PathBuf, u64);
type Outcome = Result<Arc<Scan>, String>;
/// The function that reads the transcripts; tests pass one that panics.
type Runner = fn(&Path, &str, SystemTime) -> Scan;

struct Done {
    at: Instant,
    /// The same moment as a date, for the answer's `measured_at`.
    wall: DateTime<Utc>,
    scan: Arc<Scan>,
}

#[derive(Default)]
struct Entry {
    done: Option<Done>,
    failed: Option<(Instant, String)>,
    running: Option<watch::Receiver<Option<Outcome>>>,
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
    /// When the scan finished.
    pub measured_at: DateTime<Utc>,
}

/// Starts the scan for `key` as a detached task and returns the channel its outcome arrives on. Called with the table locked, so no
/// second scan of the same key can start.
fn start(key: Key, runner: Runner) -> watch::Receiver<Option<Outcome>> {
    let (tx, rx) = watch::channel(None);
    tokio::spawn(async move {
        let (root, hours) = (key.0.clone(), key.1);
        let cutoff_text = (Utc::now() - chrono::Duration::hours(hours as i64)).format("%Y-%m-%dT%H:%M:%S").to_string();
        let cutoff_time = SystemTime::now() - Duration::from_secs(hours * 3600);
        let outcome: Outcome = match tokio::task::spawn_blocking(move || runner(&root, &cutoff_text, cutoff_time)).await {
            Ok(found) => Ok(Arc::new(found)),
            Err(_) => Err("The scan of the transcripts failed (it stopped unexpectedly). Nothing was counted; try again in a minute.".to_owned()),
        };
        {
            let mut table = entries().lock().unwrap();
            let e = table.entry(key).or_default();
            e.running = None;
            match &outcome {
                Ok(found) => {
                    e.done = Some(Done { at: Instant::now(), wall: Utc::now(), scan: found.clone() });
                    e.failed = None;
                }
                // The previous result, if any, stays; the error answers for a minute.
                Err(message) => e.failed = Some((Instant::now(), message.clone())),
            }
            // Past the cap, the oldest finished scans go; one in flight stays.
            while table.len() > MAX_KEPT {
                let oldest = table.iter().filter(|(_, e)| e.running.is_none()).min_by_key(|(_, e)| e.done.as_ref().map(|d| d.at)).map(|(k, _)| k.clone());
                match oldest {
                    Some(k) => table.remove(&k),
                    None => break,
                };
            }
        }
        let _ = tx.send(Some(outcome));
    });
    rx
}

async fn wait_for(mut rx: watch::Receiver<Option<Outcome>>) -> Option<Outcome> {
    loop {
        if let Some(outcome) = rx.borrow().clone() {
            return Some(outcome);
        }
        if rx.changed().await.is_err() {
            return rx.borrow().clone();
        }
    }
}

/// The scan for the last `hours` hours under `root`, from the cache when it is fresh. A refusal says the scan is still running, or
/// that it failed.
pub(crate) async fn scanned(root: &Path, hours: u64) -> Result<Fetched, String> {
    scanned_with(root, hours, scan::scan).await
}

async fn scanned_with(root: &Path, hours: u64, runner: Runner) -> Result<Fetched, String> {
    let key = (root.to_owned(), hours);
    let rx = {
        let mut table = entries().lock().unwrap();
        let e = table.entry(key.clone()).or_default();
        let done = e.done.as_ref().map(|d| (d.at.elapsed(), d.wall, d.scan.clone()));
        if let Some((age, wall, found)) = &done {
            if *age < FRESH_FOR {
                return Ok(Fetched { scan: found.clone(), age_s: Some(age.as_secs()), stale: false, measured_at: *wall });
            }
        }
        if let Some((at, message)) = &e.failed {
            if at.elapsed() < FAILED_FOR {
                return Err(message.clone());
            }
        }
        if e.running.is_none() {
            e.running = Some(start(key, runner));
        }
        // A result under 30 minutes old is better than a wait: hand it over, marked stale, while the refresh runs.
        if let Some((age, wall, found)) = done {
            if age < STALE_MAX {
                return Ok(Fetched { scan: found, age_s: Some(age.as_secs()), stale: true, measured_at: wall });
            }
        }
        e.running.clone().expect("a scan is running")
    };
    match tokio::time::timeout(WAIT, wait_for(rx)).await {
        Ok(Some(Ok(found))) => Ok(Fetched { scan: found, age_s: None, stale: false, measured_at: Utc::now() }),
        Ok(Some(Err(message))) => Err(message),
        _ => Err("The scan of the transcripts is still running (it reads every transcript in the window once). Ask again in a minute: the result is kept for five minutes once it ends.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static PANICS: AtomicUsize = AtomicUsize::new(0);
    fn panicking(_: &Path, _: &str, _: SystemTime) -> Scan {
        PANICS.fetch_add(1, Ordering::SeqCst);
        panic!("a transcript made the scan panic");
    }
    fn quick(_: &Path, _: &str, _: SystemTime) -> Scan {
        Scan { files_read: 7, ..Scan::default() }
    }

    /// Makes the finished scan of `key` look `secs` old.
    fn age(root: &Path, hours: u64, secs: u64) {
        let mut table = entries().lock().unwrap();
        let d = table.get_mut(&(root.to_owned(), hours)).unwrap().done.as_mut().unwrap();
        d.at = Instant::now() - Duration::from_secs(secs);
        d.wall = Utc::now() - chrono::Duration::seconds(secs as i64);
    }

    #[tokio::test]
    async fn a_scan_that_panics_is_an_error_for_a_minute_and_never_an_empty_result() {
        let root = PathBuf::from("panicking-scan-root");
        let before = PANICS.load(Ordering::SeqCst);
        let first = scanned_with(&root, 3, panicking).await;
        let message = first.err().expect("a panicked scan is an error, not an empty answer");
        assert!(message.contains("failed"), "{message}");
        // The next call answers from the remembered error without running the scan again.
        let second = scanned_with(&root, 3, panicking).await;
        assert_eq!(second.err().as_deref(), Some(message.as_str()));
        assert_eq!(PANICS.load(Ordering::SeqCst) - before, 1, "one scan, not two");
        assert!(entries().lock().unwrap()[&(root, 3)].done.is_none(), "nothing was cached as a result");
    }

    #[tokio::test]
    async fn a_result_under_thirty_minutes_old_is_handed_over_stale_with_its_time_and_an_older_one_is_not() {
        let root = PathBuf::from("stale-scan-root");
        let first = scanned_with(&root, 2, quick).await.unwrap();
        assert!(!first.stale && first.age_s.is_none());
        // Ten minutes old: served at once as stale, with the time it was measured.
        age(&root, 2, 600);
        let stale = scanned_with(&root, 2, quick).await.unwrap();
        assert!(stale.stale && stale.age_s.unwrap() >= 600);
        assert!((Utc::now() - stale.measured_at).num_seconds() >= 599);
        // A refresh was started for it; once it lands the result is fresh again.
        let again = loop {
            let r = scanned_with(&root, 2, quick).await.unwrap();
            if !r.stale {
                break r;
            }
            tokio::task::yield_now().await;
        };
        assert!(again.age_s.is_some());
        // Forty minutes old: not handed over; the caller waits for the new scan.
        age(&root, 2, 40 * 60);
        let waited = scanned_with(&root, 2, quick).await.unwrap();
        assert!(!waited.stale && waited.age_s.is_none(), "an old result is waited past, not served");
    }
}
