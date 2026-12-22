//! The review address when no supervisor runs: a server started as `__serve__ <port>` (the plain systemd unit) keeps
//! the share host worker and its one connector itself, with the same `ShareHostController` the supervisor uses.
//!
//! PPM's own public link is never part of it: this server has no way to run that connector, so the plan is always
//! "the review address alone", and a `shared` address gets a connector that answers 404 for every other hostname.
//!
//! Cloudflare spreads a tunnel's requests over all its connectors, so a second one would take half the reviewers.
//! That is why a server only takes the job in the account's own PPM folder, with the default database, holding
//! `share-host.lock`: a scratch server on a copy of the live database would otherwise join the live tunnel.

use crate::{
    import::adopt::system_home,
    live_home_guard,
    network::{
        supervisor_state::{publish_server_share_host, SHARE_HOST_BLOCKED, SHARE_HOST_OWNER},
        tunnel_service::ResolvedTunnelConfig,
    },
    storage,
    supervisor::{
        edge::parse_bind_ip,
        process_lock::{hold, HoldResult, ProcessLock},
        share_host::{ReconcileOptions, ShareHostController, ShareHostOwner},
        share_host_gateway::share_host_port_file,
        tunnel::{read_tunnel_config_fresh, stop_leftover_share_tunnels},
        ServeOpts,
    },
};
use serde_json::{json, Value};
use std::{
    net::{IpAddr, Ipv4Addr},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

/// Tells the worker which loopback port to forward to, since a server on a fixed port writes no `.server-port`.
pub const TARGET_PORT_ENV: &str = "PPM_SHARE_HOST_TARGET_PORT";
/// `1` runs the share host in a folder or database that is not the account's own PPM (a test, a packaged setup).
const FORCE_ENV: &str = "PPM_SHARE_HOST";
const LOCK_WAIT: Duration = Duration::from_secs(1);

const OTHER_SERVER: &str =
    "Another PPM server on this data folder already runs the review address, so this one does not.";

pub fn target_port_from_env() -> Option<u16> {
    std::env::var(TARGET_PORT_ENV).ok()?.parse().ok().filter(|&p| p != 0)
}

pub struct ServerShareHost {
    controller: Arc<ShareHostController>,
    home: PathBuf,
    profile: Option<String>,
    exe: PathBuf,
    port: u16,
    spawn_gate: tokio::sync::Mutex<()>,
    stopping: AtomicBool,
    /// The last tunnel settings that could be read: a database that is busy for a moment must not take the address down.
    tunnel: Mutex<Option<ResolvedTunnelConfig>>,
    /// Kept for as long as this process runs.
    _lock: Mutex<ProcessLock>,
}

impl ServerShareHost {
    /// Reads the settings again and applies them, as `reshare` does in a supervisor.
    pub fn reload(self: &Arc<Self>) {
        self.controller.reload(self.clone());
    }

    pub async fn shutdown(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        self.controller.shutdown_and_wait(self).await;
    }
}

impl ShareHostOwner for ServerShareHost {
    fn home(&self) -> &Path {
        &self.home
    }
    fn profile(&self) -> Option<&str> {
        self.profile.as_deref()
    }
    fn minimal(&self) -> bool {
        false
    }
    fn exe(&self) -> &Path {
        &self.exe
    }
    fn spawn_gate(&self) -> &tokio::sync::Mutex<()> {
        &self.spawn_gate
    }
    fn log(&self, level: &str, msg: &str) {
        let msg = msg.strip_prefix("[share-host] ").unwrap_or(msg);
        match level {
            "ERROR" => log_error!("share-host", "{msg}"),
            "WARN" => log_warn!("share-host", "{msg}"),
            _ => log_info!("share-host", "{msg}"),
        }
    }
    fn publish(&self, pairs: &[(&str, Value)]) {
        publish_server_share_host(&self.home, pairs);
    }
    fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }
    fn ppm_tunnel(&self) -> Result<(Option<ResolvedTunnelConfig>, bool), String> {
        let read = read_tunnel_config_fresh(&self.home, self.profile.as_deref());
        let mut last = self.tunnel.lock().unwrap_or_else(|e| e.into_inner());
        match read {
            Ok(cfg) => *last = Some(cfg),
            Err(e) if last.is_none() => return Err(e),
            Err(e) => log_warn!("share-host", "PPM's tunnel settings unreadable \u{2014} keeping the last ones: {e}"),
        }
        Ok((last.clone(), false))
    }
    fn restart_ppm_connector(self: Arc<Self>) {}
    fn worker_target_port(&self) -> Option<u16> {
        Some(self.port)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Job {
    Take,
    /// A supervisor's job, or a scratch server's non-job: nothing to say.
    NotOurs,
    /// This server would run it but cannot; the reason is shown in Settings.
    Blocked(String),
}

fn decide(opts: &ServeOpts, own_folder: bool, forced: bool, supervisor_runs: bool) -> Job {
    // A supervisor always starts its server on port 0.
    if opts.port == 0 || opts.minimal || supervisor_runs || !(own_folder || forced) {
        return Job::NotOurs;
    }
    let ip = parse_bind_ip(&opts.host);
    if !ip.is_unspecified() && ip != IpAddr::V4(Ipv4Addr::LOCALHOST) {
        return Job::Blocked(format!(
            "The review address needs PPM on 127.0.0.1 or on all addresses; this PPM listens on {ip} only."
        ));
    }
    Job::Take
}

/// Whether `home` is `.ppm-rs` or `.ppm` in the account's home folder, as the system knows it: `$HOME` is what a scratch
/// run changes, and a scratch folder may hold a copy of the live database.
fn is_own_folder(home: &Path, account_home: Option<&Path>) -> bool {
    account_home.is_some_and(|h| [".ppm-rs", ".ppm"].iter().any(|n| live_home_guard::same(&h.join(n), home)))
}

/// Takes the job for this server when it is this server's, and starts the worker and the connector in the background.
/// Only the lock and stopping a crashed server's leftovers are waited for.
pub async fn start(home: &Path, opts: &ServeOpts, port: u16) -> Option<Arc<ServerShareHost>> {
    let profile = storage::active_profile_resolved().ok()?;
    let db_file = storage::db_file_name(profile.as_deref()).ok()?;
    let own_folder = profile.is_none() && is_own_folder(home, system_home().as_deref());
    let forced = std::env::var(FORCE_ENV).is_ok_and(|v| v == "1");
    match decide(opts, own_folder, forced, live_home_guard::supervisor_runs(home, &db_file)) {
        Job::Take => {}
        Job::NotOurs => return None,
        Job::Blocked(why) => {
            block(home, &why);
            return None;
        }
    }
    let lock = match hold(&home.join("share-host.lock"), LOCK_WAIT, Duration::from_millis(50)).await {
        HoldResult::Held(lock) => lock,
        HoldResult::Busy { holder_pid } => {
            if let Some(pid) = holder_pid {
                log_info!("share-host", "share-host.lock is held by PID {pid}");
            }
            block(home, OTHER_SERVER);
            return None;
        }
        HoldResult::Error(e) => {
            block(home, &format!("The review address could not start: share-host.lock cannot be taken ({e})."));
            return None;
        }
    };
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => {
            block(home, &format!("The review address could not start: PPM's own program was not found ({e})."));
            return None;
        }
    };
    // Read before the new worker starts, which removes the file.
    let old_port = std::fs::read_to_string(share_host_port_file(home)).ok().and_then(|s| s.trim().parse().ok());
    let stopped = stop_leftover_share_tunnels(home, old_port).await;
    if stopped > 0 {
        log_info!("share-host", "Stopped {stopped} tunnel connector(s) a previous PPM left running");
    }

    let owner = Arc::new(ServerShareHost {
        controller: Arc::new(ShareHostController::new()),
        home: home.to_path_buf(),
        profile,
        exe,
        port,
        spawn_gate: tokio::sync::Mutex::new(()),
        stopping: AtomicBool::new(false),
        tunnel: Mutex::new(None),
        _lock: Mutex::new(lock),
    });
    owner.publish(&[(SHARE_HOST_OWNER, json!(std::process::id()))]);
    let starting = owner.clone();
    tokio::spawn(async move {
        starting.controller.init_on_startup(starting.clone(), None, ReconcileOptions::default()).await;
    });
    Some(owner)
}

fn block(home: &Path, why: &str) {
    log_warn!("share-host", "{why}");
    publish_server_share_host(home, &[(SHARE_HOST_BLOCKED, json!(why))]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        network::{share_host::resolve_share_host_config, supervisor_state::read_status, tunnel_service::resolve_tunnel_config},
        supervisor::{
            process_lock::try_hold,
            share_host::{plan_share_host, ShareHostPlan},
        },
    };

    fn opts(port: u16, host: &str, minimal: bool) -> ServeOpts {
        ServeOpts { port, host: host.into(), profile: None, minimal }
    }

    fn owner(home: &Path) -> Arc<ServerShareHost> {
        let HoldResult::Held(lock) = try_hold(&home.join("share-host.lock")) else { panic!("lock") };
        Arc::new(ServerShareHost {
            controller: Arc::new(ShareHostController::new()),
            home: home.to_path_buf(),
            profile: None,
            exe: PathBuf::from("/nonexistent"),
            port: 3211,
            spawn_gate: tokio::sync::Mutex::new(()),
            stopping: AtomicBool::new(false),
            tunnel: Mutex::new(None),
            _lock: Mutex::new(lock),
        })
    }

    #[test]
    fn only_an_unsupervised_server_in_the_accounts_own_folder_takes_the_job() {
        let live = opts(3210, "0.0.0.0", false);
        assert_eq!(decide(&live, true, false, false), Job::Take);
        for host in ["127.0.0.1", "::"] {
            assert_eq!(decide(&opts(3210, host, false), true, false, false), Job::Take, "{host}");
        }
        // The supervisor's own server, minimal mode, a supervisor in the folder, a scratch folder.
        assert_eq!(decide(&opts(0, "127.0.0.1", false), true, true, false), Job::NotOurs);
        assert_eq!(decide(&opts(3210, "0.0.0.0", true), true, true, false), Job::NotOurs);
        assert_eq!(decide(&live, true, true, true), Job::NotOurs);
        assert_eq!(decide(&live, false, false, false), Job::NotOurs);
        // Asked for on purpose, which lifts the folder rule only.
        assert_eq!(decide(&live, false, true, false), Job::Take);
        // The worker reaches PPM over 127.0.0.1.
        assert!(matches!(decide(&opts(3210, "192.0.2.7", false), true, true, false), Job::Blocked(why) if why.contains("192.0.2.7")));
    }

    #[test]
    fn a_scratch_folder_is_not_the_accounts_own_whatever_it_is_called() {
        let account = tempfile::tempdir().unwrap();
        let scratch = tempfile::tempdir().unwrap();
        for dir in [account.path().join(".ppm-rs"), account.path().join("data"), scratch.path().join(".ppm-rs")] {
            std::fs::create_dir(dir).unwrap();
        }
        let own = |home: PathBuf| is_own_folder(&home, Some(account.path()));
        assert!(own(account.path().join(".ppm-rs")));
        assert!(!own(account.path().join("data")));
        // `HOME` pointed at a scratch folder with a copy of the live database in its `.ppm-rs`.
        assert!(!own(scratch.path().join(".ppm-rs")));
        // Where the system names no home (Windows), no folder is.
        assert!(!is_own_folder(&account.path().join(".ppm-rs"), None));
    }

    #[test]
    fn unreadable_tunnel_settings_keep_the_last_ones_and_the_public_link_is_never_on() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("ppm-rs.db");
        let named = json!({
            "enabled": true, "mode": "named", "namedTunnelToken": "ppm-tok", "namedTunnelHostname": "ppm.example.test",
            "zoneID": "a".repeat(32), "accountID": "b".repeat(32),
        });
        let owner = owner(dir.path());

        std::fs::write(&db, "not a database, and never was one before this server started").unwrap();
        assert!(owner.ppm_tunnel().is_err());

        std::fs::remove_file(&db).unwrap();
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute("CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)", []).unwrap();
        conn.execute("INSERT INTO settings VALUES ('tunnel', ?1)", [named.to_string()]).unwrap();
        drop(conn);
        assert_eq!(owner.ppm_tunnel().unwrap(), (Some(resolve_tunnel_config(Some(&named))), false));

        std::fs::write(&db, "damaged while the connector runs").unwrap();
        let (cfg, link_on) = owner.ppm_tunnel().unwrap();
        // PPM's public link is switched on in these settings; here that must not hand the hostname to PPM's connector.
        let share = resolve_share_host_config(Some(&json!({"enabled": true, "mode": "shared", "hostname": "review.example.test"})));
        assert_eq!(
            plan_share_host(&share, cfg.as_ref(), link_on),
            ShareHostPlan::SharedOwn { hostname: "review.example.test".into(), token: "ppm-tok".into() }
        );
    }

    #[tokio::test]
    async fn a_folder_another_server_holds_is_left_alone_and_settings_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let first = owner(dir.path());
        block(dir.path(), OTHER_SERVER);
        assert!(matches!(
            hold(&dir.path().join("share-host.lock"), Duration::from_millis(60), Duration::from_millis(20)).await,
            HoldResult::Busy { .. }
        ));
        assert_eq!(crate::network::share_host::not_applied_reason(&read_status(dir.path())), Some(OTHER_SERVER));
        drop(first);
    }
}
