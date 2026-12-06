//! The CLIs the host reported (`spawned` events), so that two CLIs never write one transcript (docs/design/sdk-host.md
//! §3, "No two CLIs on one session") and a dead host's CLIs are swept (§3, "Host death", 3).

use crate::proc;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliRecord {
    pub pid: u32,
    /// The start time the host read (or Rust read, when the host could not), so a reused pid is not taken for it.
    pub start: Option<String>,
    /// The query that spawned it.
    pub q: String,
}

#[derive(Default)]
struct Records {
    /// The last CLI of each Claude session.
    by_session: HashMap<String, CliRecord>,
    /// CLIs of queries that named no session (one-shots); swept with the rest.
    unnamed: Vec<CliRecord>,
}

#[derive(Clone, Default)]
pub struct CliRegistry {
    records: Arc<Mutex<Records>>,
    /// The last [`CliRegistry::snapshot`]: what the live CLIs had started, for when they die with the host.
    last_leftovers: Arc<Mutex<Vec<proc::Leftover>>>,
}

/// How long a closed or dead CLI's leftovers get to exit on their own before they are ended (TS
/// `reapCliLeftovers`' 3 s).
pub const LEFTOVER_GRACE: Duration = Duration::from_secs(3);

impl CliRegistry {
    fn lock(&self) -> std::sync::MutexGuard<'_, Records> {
        self.records.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A `spawned` event of query `q`, which runs `session` (when it names one).
    pub fn record(&self, session: Option<&str>, q: &str, pid: u32, start: Option<String>) {
        let start = start.or_else(|| proc::start_time(pid));
        let record = CliRecord { pid, start, q: q.to_owned() };
        let mut records = self.lock();
        match session {
            Some(session) => {
                records.by_session.insert(session.to_owned(), record);
            }
            None => records.unnamed.push(record),
        }
    }

    /// An `exit` event: that CLI is gone.
    pub fn exited(&self, pid: u32) {
        let mut records = self.lock();
        records.by_session.retain(|_, r| r.pid != pid);
        records.unnamed.retain(|r| r.pid != pid);
    }

    pub fn session(&self, session: &str) -> Option<CliRecord> {
        self.lock().by_session.get(session).cloned()
    }

    pub fn all(&self) -> Vec<CliRecord> {
        let records = self.lock();
        records.by_session.values().chain(records.unnamed.iter()).cloned().collect()
    }

    /// Before any query that names `session` opens: its last CLI must be gone. A live one is killed (its group on
    /// Unix, its tree on Windows) and waited for up to `wait`; if it cannot be seen to exit, the open must not go
    /// ahead.
    pub async fn ensure_gone(&self, session: &str, wait: Duration) -> Result<(), String> {
        let Some(record) = self.session(session) else { return Ok(()) };
        if proc::alive(record.pid, record.start.as_deref()) {
            proc::kill(record.pid, record.start.as_deref());
            let until = Instant::now() + wait;
            while proc::alive(record.pid, record.start.as_deref()) {
                if Instant::now() >= until {
                    return Err("the previous Claude process for this chat did not stop".to_owned());
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
        let mut records = self.lock();
        if records.by_session.get(session) == Some(&record) {
            records.by_session.remove(session);
        }
        Ok(())
    }

    /// What query `q`'s CLI has started that could outlive it (Windows; empty elsewhere): read before it is closed,
    /// as TS's `abortAndReap` reads it around the abort.
    pub fn leftovers_of_query(&self, q: &str) -> Vec<proc::Leftover> {
        self.all().into_iter().filter(|r| r.q == q).flat_map(|r| proc::leftovers(r.pid, r.start.as_deref())).collect()
    }

    /// Records what every live CLI has started (Windows, at each host ping): a CLI dies with the host before anything
    /// can be read, and its MCP servers no longer name a live parent, so only an earlier reading finds them.
    pub fn snapshot(&self) {
        let all: Vec<proc::Leftover> = self.all().into_iter().flat_map(|r| proc::leftovers(r.pid, r.start.as_deref())).collect();
        *self.last_leftovers.lock().unwrap_or_else(|e| e.into_inner()) = all;
    }

    /// The last [`CliRegistry::snapshot`], emptied.
    pub fn take_snapshot(&self) -> Vec<proc::Leftover> {
        std::mem::take(&mut *self.last_leftovers.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// A dead host's CLIs: SIGTERM to each group now, SIGKILL to what is left `grace` later (Rust's copy of the
    /// host's `endProcessGroup`). Records stay until the CLI is gone, so a resume in between kills first.
    pub fn sweep(&self, grace: Duration) -> tokio::task::JoinHandle<()> {
        let records = self.all();
        for r in &records {
            if proc::alive(r.pid, r.start.as_deref()) {
                proc::terminate(r.pid, r.start.as_deref());
            }
        }
        let registry = self.clone();
        tokio::spawn(async move {
            let until = Instant::now() + grace;
            let mut left = records;
            loop {
                left.retain(|r| proc::alive(r.pid, r.start.as_deref()));
                for gone in registry.all().into_iter().filter(|r| !left.contains(r)) {
                    if !proc::alive(gone.pid, gone.start.as_deref()) {
                        registry.exited(gone.pid);
                    }
                }
                if left.is_empty() {
                    return;
                }
                if Instant::now() >= until {
                    for r in &left {
                        proc::kill(r.pid, r.start.as_deref());
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    for r in left.iter().filter(|r| !proc::alive(r.pid, r.start.as_deref())) {
                        registry.exited(r.pid);
                    }
                    return;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
    }
}

/// Told what a closed or dead CLI left running, before the grace (`Config::track_leftovers`).
pub type TrackFn = Arc<dyn Fn(&[proc::Leftover]) + Send + Sync>;

/// After `grace`, ends whichever of `leftovers` are still the same processes (TS `reapCliLeftovers`).
pub fn reap_later(leftovers: Vec<proc::Leftover>, grace: Duration, log: crate::host::LogFn, track: Option<&TrackFn>) {
    if leftovers.is_empty() {
        return;
    }
    if let Some(track) = track {
        track(&leftovers);
    }
    tokio::spawn(async move {
        tokio::time::sleep(grace).await;
        let ended = tokio::task::spawn_blocking(move || proc::reap(&leftovers)).await.unwrap_or(0);
        if ended > 0 {
            log(&format!("ended {ended} process(es) a stopped Claude CLI left running (MCP servers)"));
        }
    });
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;

    fn group(script: &str) -> std::process::Child {
        // Each script prints `ready` once its traps are set, so no signal lands before them.
        use std::io::BufRead;
        let mut child = std::process::Command::new("sh")
            .args(["-c", script])
            .process_group(0)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        assert_eq!(line, "ready\n");
        child
    }

    #[tokio::test]
    async fn a_live_cli_is_killed_before_its_session_opens_again() {
        let reg = CliRegistry::default();
        let mut cli = group(r#"trap "" TERM; echo ready; while :; do sleep 1; done"#);
        reg.record(Some("s1"), "q1", cli.id(), None);
        assert!(reg.session("s1").unwrap().start.is_some(), "start time read when the host sent none");
        let reaper = std::thread::spawn(move || cli.wait());
        reg.ensure_gone("s1", Duration::from_secs(5)).await.unwrap();
        reaper.join().unwrap().unwrap();
        assert_eq!(reg.session("s1"), None);
        // A session with no record, or whose CLI already exited, opens at once.
        reg.ensure_gone("s2", Duration::from_secs(5)).await.unwrap();
    }

    #[tokio::test]
    async fn sweep_terms_then_kills_what_ignores_it() {
        let reg = CliRegistry::default();
        let mut polite = group("echo ready; exec sleep 30");
        let mut stubborn = group(r#"trap "" TERM; echo ready; while :; do sleep 1; done"#);
        reg.record(Some("a"), "q1", polite.id(), None);
        reg.record(None, "q2", stubborn.id(), None);
        let (p, s) = (polite.id(), stubborn.id());
        let reap = std::thread::spawn(move || (polite.wait().unwrap(), stubborn.wait().unwrap()));
        let started = Instant::now();
        let sweeping = reg.sweep(Duration::from_millis(800));
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(!proc::alive(p, None), "SIGTERM ended the polite one");
        assert!(proc::alive(s, None), "the stubborn one waits for the grace");
        sweeping.await.unwrap();
        let (a, b) = reap.join().unwrap();
        assert!(!a.success() && !b.success());
        assert!(started.elapsed() >= Duration::from_millis(800));
        assert!(reg.all().is_empty(), "records cleared once the CLIs are gone");
    }
}

#[cfg(test)]
mod reap_later_tests {
    use super::*;

    /// What a closed or dead CLI left is handed to the tracker before the grace starts: the server records it where
    /// its supervisor's kill (stop, upgrade, health) and its next start look, so a server killed within the grace
    /// still has those processes ended.
    #[tokio::test]
    async fn leftovers_are_tracked_before_the_grace() {
        let seen: Arc<Mutex<Vec<proc::Leftover>>> = Arc::default();
        let sink = seen.clone();
        let track: TrackFn = Arc::new(move |l: &[proc::Leftover]| sink.lock().unwrap().extend_from_slice(l));
        let gone = proc::Leftover { pid: u32::MAX - 7, created: 1 };
        reap_later(vec![gone.clone()], Duration::from_secs(3600), Arc::new(|_| {}), Some(&track));
        assert_eq!(*seen.lock().unwrap(), vec![gone], "tracked at once, not after the hour");
        reap_later(Vec::new(), Duration::ZERO, Arc::new(|_| {}), Some(&track));
        assert_eq!(seen.lock().unwrap().len(), 1, "nothing to track, no call");
    }
}
