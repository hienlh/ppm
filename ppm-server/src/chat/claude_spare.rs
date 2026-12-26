//! A Claude CLI started before the chat that will use it exists (TS `src/providers/claude-warm-spare.ts`).
//!
//! A new chat's first message waits ~1.4 s for the CLI to boot; one started while the new-chat composer is open is
//! ready in ~40 ms. Each costs ~500 MB, so spares exist only while somebody is about to type, expire when nobody does,
//! and are capped. A spare is spawned under a session id chosen now: `claim` hands that id to the next chat created in
//! the project, and that chat's first turn takes the process over through `adopt`, but only when it would have spawned
//! exactly that process (`claude_warm::SpawnPrint`). Any difference closes the spare and the turn starts cold. A spare
//! closed unused has written nothing (the CLI writes its transcript on the first message), so its id can still start
//! cold.
//!
//! Each spare is a task that owns its process: it reads the CLI's output while it waits (a CLI that dies or starts work
//! of its own goes at once), keeps its own expiry, and hands the process over on `adopt`.

use super::claude_warm::{idle_wait, Idle, Parked};
use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

/// `DEFAULT_LIMITS`: how long an unclaimed spare stays from the last offer, how long a claimed one waits for its first
/// message, and how many live at once across every project.
#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub(crate) idle: Duration,
    pub(crate) claimed: Duration,
    pub(crate) max: usize,
}

pub(crate) const LIMITS: Limits = Limits { idle: Duration::from_secs(5 * 60), claimed: Duration::from_secs(60), max: 2 };

/// `minWarmSpareHostMemory`: a host with less RAM than this never starts one.
pub(crate) const MIN_HOST_MEMORY_KB: u64 = 8 * 1024 * 1024;

enum Ask {
    /// Offered again: wait the idle time from now.
    Offered,
    /// Claimed by a new chat: wait for its first message.
    Claimed,
    /// Hand the process to the turn that adopts it.
    Adopt(oneshot::Sender<Parked>),
    Close(&'static str),
}

struct Entry {
    key: String,
    fingerprint: String,
    claimed: bool,
    /// Offer order, oldest first, for eviction.
    born: u64,
    asks: mpsc::UnboundedSender<Ask>,
}

#[derive(Default)]
struct Book {
    spares: HashMap<String, Entry>,
    born: u64,
}

/// Every spare of the server, keyed by the session id each was spawned under.
#[derive(Clone)]
pub(crate) struct Spares {
    book: Arc<Mutex<Book>>,
    limits: Limits,
}

impl Default for Spares {
    fn default() -> Self {
        Self::new(LIMITS)
    }
}

impl Spares {
    pub(crate) fn new(limits: Limits) -> Self {
        Self { book: Arc::default(), limits }
    }

    /// Keeps a spare ready for `key` (a project folder). One already waiting there with the same fingerprint is kept and
    /// its expiry pushed back (`start` is dropped unused); one with any other is replaced, and `start` spawns the new
    /// process under `id`. Returns the waiting spare's session id.
    pub(crate) fn offer<F>(&self, key: &str, fingerprint: &str, id: String, start: F) -> String
    where
        F: Future<Output = io::Result<Parked>> + Send + 'static,
    {
        let mut book = self.book.lock().unwrap();
        if let Some((id, entry)) = book.spares.iter().find(|(_, e)| e.key == key && !e.claimed) {
            if entry.fingerprint == fingerprint {
                let _ = entry.asks.send(Ask::Offered);
                return id.clone();
            }
            let id = id.clone();
            if let Some(old) = book.spares.remove(&id) {
                let _ = old.asks.send(Ask::Close("replaced"));
            }
        }
        // Oldest first, and a claimed spare last: its first message is at most seconds away.
        while book.spares.len() >= self.limits.max.max(1) {
            let Some(victim) = book.spares.iter().min_by_key(|(_, e)| (e.claimed, e.born)).map(|(id, _)| id.clone()) else { break };
            if let Some(old) = book.spares.remove(&victim) {
                let _ = old.asks.send(Ask::Close("evicted"));
            }
        }
        let (asks, inbox) = mpsc::unbounded_channel();
        book.born += 1;
        let born = book.born;
        book.spares.insert(id.clone(), Entry { key: key.to_owned(), fingerprint: fingerprint.to_owned(), claimed: false, born, asks });
        drop(book);
        tokio::spawn(run(self.clone(), Spawned { session: id.clone(), key: key.to_owned(), born }, start, inbox));
        id
    }

    /// Hands the spare waiting for `key` to the chat being created there.
    pub(crate) fn claim(&self, key: &str) -> Option<String> {
        let mut book = self.book.lock().unwrap();
        let (id, entry) = book.spares.iter_mut().find(|(_, e)| e.key == key && !e.claimed)?;
        entry.claimed = true;
        let _ = entry.asks.send(Ask::Claimed);
        Some(id.clone())
    }

    /// Takes over the spare started for `session`, when the turn would have spawned exactly it. One that differs is
    /// closed rather than kept: its chat is starting cold, and no other chat can have its id.
    pub(crate) async fn adopt(&self, session: &str, fingerprint: &str) -> Option<Parked> {
        let entry = self.book.lock().unwrap().spares.remove(session)?;
        if entry.fingerprint != fingerprint {
            log_info!("sdk", "session={session} warm CLI does not match this turn's options — starting cold");
            let _ = entry.asks.send(Ask::Close("options_changed"));
            return None;
        }
        let (reply, parked) = oneshot::channel();
        entry.asks.send(Ask::Adopt(reply)).ok()?;
        parked.await.ok()
    }

    /// Whether a spare is waiting under `session` (claimed or not).
    #[cfg(all(test, unix))]
    pub(crate) fn holds(&self, session: &str) -> bool {
        self.book.lock().unwrap().spares.contains_key(session)
    }

    /// Forgets the spare, unless its id now names another (an id is never reused, but `born` makes it certain).
    fn forget(&self, spawned: &Spawned) {
        let mut book = self.book.lock().unwrap();
        if book.spares.get(&spawned.session).is_some_and(|e| e.born == spawned.born) {
            book.spares.remove(&spawned.session);
        }
    }
}

struct Spawned {
    session: String,
    key: String,
    born: u64,
}

async fn run(
    spares: Spares,
    spawned: Spawned,
    process: impl Future<Output = io::Result<Parked>>,
    mut inbox: mpsc::UnboundedReceiver<Ask>,
) {
    let session = spawned.session.as_str();
    let mut deadline = tokio::time::Instant::now() + spares.limits.idle;
    let mut claimed = false;
    // A turn that adopted the spare before its CLI finished starting: it gets the CLI once started, or a cold start.
    let mut adopter: Option<oneshot::Sender<Parked>> = None;
    // The handshake is waited on beside the spare's commands and deadline: a CLI that never answers `initialize` still
    // expires, is replaced or evicted, and never holds the turn that adopted it. Dropping the start future drops the
    // child with it (`kill_on_drop`), and a waiting adopter's reply, which sends that turn to a cold start.
    let start = process;
    tokio::pin!(start);
    let mut parked = loop {
        tokio::select! {
            started = &mut start => match started {
                Ok(parked) => break parked,
                Err(e) => {
                    // A CLI that cannot start (a broken MCP entry, a missing binary) is dropped before a turn can adopt it.
                    log_warn!("sdk", "warm CLI session={session} for {} failed to start: {e}", spawned.key);
                    spares.forget(&spawned);
                    return;
                }
            },
            // An adopted spare is out of the book: nothing else can ask it anything.
            ask = inbox.recv(), if adopter.is_none() => match ask {
                Some(Ask::Offered) => deadline = tokio::time::Instant::now() + spares.limits.idle,
                Some(Ask::Claimed) => {
                    claimed = true;
                    deadline = tokio::time::Instant::now() + spares.limits.claimed;
                }
                Some(Ask::Adopt(reply)) => adopter = Some(reply),
                Some(Ask::Close(why)) => {
                    log_info!("sdk", "session={session} warm CLI closed while starting ({why})");
                    spares.forget(&spawned);
                    return;
                }
                None => return,
            },
            _ = tokio::time::sleep_until(deadline) => {
                let why = if adopter.is_some() { "adopt_timeout" } else if claimed { "claimed_unused" } else { "expired" };
                log_info!("sdk", "session={session} warm CLI never finished starting ({why})");
                spares.forget(&spawned);
                return;
            }
        }
    };
    log_info!("sdk", "session={session} warm CLI started for {}", spawned.key);
    if let Some(reply) = adopter {
        if let Err(parked) = reply.send(parked) {
            parked.close(session, "adopt_abandoned");
        }
        return;
    }
    loop {
        let ask = tokio::select! {
            step = idle_wait(&mut parked, inbox.recv()) => match step {
                Idle::Command(ask) => ask,
                // A spare has run no turn of a chat, so there is nothing to show a suggestion in.
                Idle::Tick | Idle::Frame(_) => continue,
                // Nobody's chat yet: a turn another session opened on it has nowhere to be shown.
                step @ (Idle::Gone(_) | Idle::OwnTurn) => {
                    let why = if let Idle::Gone(why) = step { why } else { "idle_output" };
                    spares.forget(&spawned);
                    parked.close(session, why);
                    return;
                }
            },
            _ = tokio::time::sleep_until(deadline) => Some(Ask::Close(if claimed { "claimed_unused" } else { "expired" })),
        };
        match ask {
            Some(Ask::Offered) => deadline = tokio::time::Instant::now() + spares.limits.idle,
            Some(Ask::Claimed) => {
                claimed = true;
                deadline = tokio::time::Instant::now() + spares.limits.claimed;
            }
            Some(Ask::Adopt(reply)) => {
                if let Err(parked) = reply.send(parked) {
                    parked.close(session, "adopt_abandoned");
                }
                return;
            }
            Some(Ask::Close(why)) => {
                spares.forget(&spawned);
                parked.close(session, why);
                return;
            }
            // Every sender went: the registry itself was dropped.
            None => {
                parked.close(session, "closed_all");
                return;
            }
        }
    }
}

/// The host's physical memory in KiB, when the platform says (`os.totalmem`).
pub(crate) fn host_memory_kb() -> Option<u64> {
    crate::metrics::total_memory_kb()
}

/// The server's spares.
pub(crate) fn spares() -> &'static Spares {
    static SPARES: std::sync::OnceLock<Spares> = std::sync::OnceLock::new();
    SPARES.get_or_init(Spares::default)
}

/// `POST /chat/prewarm`: a new-chat composer is open in `project`, so start the CLI its first message will run on, from
/// the picks that message will carry (`prewarm` in TS `claude-agent-sdk.ts`). The arguments are built as that turn
/// builds them (`claude_spawn::plan`); anything this cannot foresee only makes the turn start cold. Nothing is started
/// for the Assistant, on a host under 8 GB, or, where PPM manages Claude accounts, without the account the tab claimed.
pub(crate) async fn prewarm(server: crate::Server, project: String, cwd: std::path::PathBuf, body: serde_json::Value) {
    use super::claude_spawn as spawn;
    use serde_json::Value;
    if project == crate::assistant::sessions::PROJECT || !cwd.is_dir() || host_memory_kb().is_none_or(|kb| kb < MIN_HOST_MEMORY_KB) {
        return;
    }
    let (home, key, wanted) = (server.home.clone(), project.clone(), body["accountId"].as_str().map(str::to_owned));
    let read = crate::api::db(server.clone(), move |db| {
        use rusqlite::OptionalExtension;
        let raw: Option<String> = db.query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get(0)).optional()?;
        let ai: Value = serde_json::from_str(raw.as_deref().unwrap_or("{}"))?;
        // A chat that does not exist yet: no design, no extension binding, not a manager.
        let sessions_on = spawn::sessions_on(db, &ai, &key, "", false, false);
        let accounts = crate::accounts::store::all(db, "claude")?;
        // Its turn runs on the account the tab claimed (the new chat is bound to it); without one, nothing to foresee.
        let token = if accounts.is_empty() {
            Some(None)
        } else {
            match wanted.filter(|id| accounts.iter().any(|a| a["id"] == id.as_str() && a["status"] == "active" && a["reauthRequired"] != true)) {
                Some(id) => crate::accounts::store::tokens(db, &home, "claude", &id)?
                    .and_then(|t| t["accessToken"].as_str().map(|s| Some(s.to_owned()))),
                None => None,
            }
        };
        Ok((ai, sessions_on, token))
    })
    .await;
    let Ok((mut ai, sessions_on, Some(token))) = read else { return };
    // The thinking pick the tab's first message will carry (TS `prewarm`'s `thinkingBudget`), as that turn applies it.
    super::session_thinking::apply(&mut ai, "claude", body["thinking"].as_bool().map(super::session_thinking::budget_of));
    let provider = &ai["providers"]["claude"];
    let mode = body["permissionMode"]
        .as_str()
        .filter(|m| matches!(*m, "default" | "acceptEdits" | "plan" | "bypassPermissions"))
        .or(provider["permission_mode"].as_str())
        .unwrap_or("bypassPermissions")
        .to_owned();
    let model = body["model"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or(provider["model"].as_str().filter(|s| !s.is_empty()))
        .unwrap_or("claude-opus-5-6")
        .to_owned();
    let effort = body["effort"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or(provider["effort"].as_str().filter(|s| !s.is_empty()))
        // A new install's default (`DEFAULT_CONFIG`: high) when the settings name no effort at all.
        .or_else(|| provider.get("effort").is_none().then_some("high"))
        .filter(|e| crate::assistant::persona::EFFORT_LEVELS.contains(e))
        .map(str::to_owned);
    let limit = provider["max_turns"].as_u64().unwrap_or(1000).to_string();
    let id = uuid::Uuid::new_v4().to_string();
    let plan = spawn::plan(spawn::Inputs {
        server: &server,
        project: &project,
        id: &id,
        started: false,
        mode: &mode,
        model: &model,
        effort: effort.as_deref(),
        binding: &Value::Null,
        extension_turn: false,
        restricted: false,
        design: false,
        sessions_on,
        tabs_on: crate::tab_tools::any_on(&ai),
        ai: &ai,
        assistant_cfg: &Value::Null,
        limit: &limit,
        ppm_tools: true,
        worktree: None,
        // A spare follows the provider's "1M context" switch as it is now; turned since, the turn's own argv names the
        // model differently and the spare is not taken.
        one_m: None,
    })
    .await;
    let plan = match plan {
        Ok(plan) => plan,
        Err(e) => return log_warn!("sdk", "prewarm failed: {e}"),
    };
    let mut env = spawn::child_env(&server, &project, &plan.chat_token);
    env.extend(plan.context_env.iter().cloned());
    let login = crate::accounts::CliLogin { token: token.clone(), ..Default::default() };
    // The hooks a turn would send (`socket.rs`): the same in every mode.
    let hooks_init = spawn::chat_init(&ai);
    let digest = {
        let args: Vec<&str> = plan.args.iter().map(String::as_str).collect();
        let paths: Vec<String> = plan.config_paths().into_iter().map(str::to_owned).collect();
        spawn::print(&args, &paths, spawn::Facts {
            cwd: &cwd,
            env: &env,
            restricted: false,
            assistant_cfg: &Value::Null,
            binding: &Value::Null,
            design: false,
            specs: plan.spec_access.as_ref().map(|a| [a.has_specs(), a.has_sessions()]),
            config_dir: &login.config_dir,
            init: &hooks_init,
        })
        .digest(token.as_deref())
    };
    let ttl = super::claude_warm::credential_cache_ttl_ms(provider, token.as_deref());
    #[cfg_attr(not(test), allow(unused_mut))]
    let mut cli = crate::app_files::claude_cli();
    // A test's fake CLI for the folder, as the chat's own turn takes it (`socket::set_test_cli`).
    #[cfg(test)]
    if let Some(fake) = super::socket::test_cli_for(&cwd) {
        cli = fake;
    }
    // `ai.claude_sdk_host`: the spare is a query on the SDK host, with the options its turn would open (`prewarm`).
    let host_options = if super::sdk_host::enabled() {
        let env = super::claude_env::query_env(super::claude_env::EnvInputs {
            server: &server,
            project: &project,
            assistant: false,
            token: token.as_deref(),
            ai: &ai,
            config_dir: None,
            session_id: Some(&id),
            chat_token: Some(&plan.chat_token),
        });
        let user_servers = crate::basic::mcp_auth::servers_for(&server, &cwd.to_string_lossy()).await;
        let model = body["model"].as_str().filter(|s| !s.is_empty()).or(provider["model"].as_str().filter(|s| !s.is_empty()));
        let options = spawn::host_options(&plan, spawn::OptionInputs {
            cli: std::path::Path::new(&cli),
            cwd: &cwd,
            id: &id,
            started: false,
            mode: &mode,
            model,
            effort: effort.as_deref(),
            provider,
            restricted: false,
            extension_policy: false,
            env: &env,
            user_servers,
            limit: &limit,
            one_m: None,
            prompt_suggestions: crate::suggestions::settings::claude_native_on(&ai),
        });
        match options {
            Ok(options) => Some(options),
            Err(e) => return log_warn!("sdk", "prewarm failed: {e}"),
        }
    } else {
        None
    };
    let key = cwd.to_string_lossy().into_owned();
    let (print, session) = (digest.clone(), id.clone());
    spares().offer(&key, &digest, id, async move {
        // The spare reads its MCP config files while it starts; they are removed once it answered `initialize`, or failed to.
        let mcp_reading = if host_options.is_none() { Some(plan.config_files().for_start()?) } else { None };
        let mut conn = match host_options {
            Some(options) => {
                let host = super::sdk_host::host().map_err(std::io::Error::other)?;
                crate::claude::Connection::open_host(crate::claude_host::Open { host, session: session.clone(), options, hooks_init: Some(hooks_init.clone()), prompt: None }).await?
            }
            None => {
                let args: Vec<&str> = plan.args.iter().map(String::as_str).collect();
                crate::claude::Connection::spawn_with_env(cli.as_ref(), &cwd, &login, &args, false, &env)?
            }
        };
        let guard = server.spawn_tracker.track(conn.pid(), "claude", Some(session));
        let init = conn.initialize_with(hooks_init).await?;
        drop(mcp_reading);
        super::claude_models::remember(&server.home, &init["models"]);
        let spawn::Plan { args, extension_access, spec_access, db_access, design_access, tab_access, assistant_access, chat_token, .. } = plan;
        let mut keep = super::claude_warm::Keep::new();
        keep.hold(Some(chat_token));
        keep.hold(extension_access);
        keep.hold(spec_access);
        keep.hold(db_access);
        keep.hold(design_access);
        keep.hold(tab_access);
        keep.hold(assistant_access);
        keep.hold(Some(guard));
        Ok(Parked::new(conn, keep, print, args, std::time::Instant::now(), ttl))
    });
}


#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::accounts::CliLogin;
    use crate::claude::Connection;
    use std::time::Instant;

    struct Fake {
        dir: tempfile::TempDir,
        cli: std::path::PathBuf,
    }

    /// A CLI that logs its start and then waits on stdin; `die` makes it exit. Its stdin closing does not: dropping a
    /// `Connection` closes that pipe as well as killing the child, so a fake that ended at EOF would look killed even
    /// with the kill gone, and "its CLI killed" below would test nothing. Warmed up once by
    /// [`crate::test_fakes::write_fake`], so the spare limits below time the fake, not macOS's first-run check of it.
    fn fake() -> Fake {
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("cli.py");
        crate::test_fakes::write_fake(&cli, r#"#!/usr/bin/env python3
import json, os, sys, time
open(os.path.join(os.path.dirname(sys.argv[0]), "starts"), "a").write(sys.argv[-1] + "\n")
open(os.path.join(os.path.dirname(sys.argv[0]), "pid-" + sys.argv[-1]), "w").write(str(os.getpid()))
if "--die-soon" in sys.argv:
    time.sleep(0.3)
    sys.exit(0)
for line in sys.stdin:
    if json.loads(line).get("request", {}).get("subtype") == "die":
        sys.exit(0)
time.sleep(60)
"#);
        Fake { dir, cli }
    }

    impl Fake {
        /// Offers a spare whose process is this fake, under a fresh id.
        fn offer(&self, spares: &Spares, key: &str, print: &str) -> String {
            self.offer_with(spares, key, print, false)
        }
        fn offer_with(&self, spares: &Spares, key: &str, print: &str, die_soon: bool) -> String {
            let (cli, cwd, owned) = (self.cli.clone(), self.dir.path().to_owned(), print.to_owned());
            let session = uuid::Uuid::new_v4().to_string();
            let id = session.clone();
            spares.offer(key, print, id, async move {
                let args: Vec<&str> = if die_soon { vec!["--die-soon", session.as_str()] } else { vec![session.as_str()] };
                let conn = Connection::spawn(&cli, &cwd, &CliLogin::default(), &args)?;
                Ok(Parked::new(conn, super::super::claude_warm::Keep::new(), owned, Vec::new(), Instant::now(), 1000))
            })
        }
        /// Offers a spare whose CLI starts but never answers `initialize` (it reads stdin and stays up).
        fn offer_stalled(&self, spares: &Spares, key: &str, print: &str) -> String {
            let (cli, cwd, owned) = (self.cli.clone(), self.dir.path().to_owned(), print.to_owned());
            let session = uuid::Uuid::new_v4().to_string();
            let id = session.clone();
            spares.offer(key, print, id, async move {
                let mut conn = Connection::spawn(&cli, &cwd, &CliLogin::default(), &[session.as_str()])?;
                conn.initialize_with(serde_json::json!({})).await?;
                Ok(Parked::new(conn, super::super::claude_warm::Keep::new(), owned, Vec::new(), Instant::now(), 1000))
            })
        }
        /// Whether the CLI started under `session` has gone (exited or reaped; a zombie counts as gone). Asked through
        /// [`crate::platform::PinnedProcess::open`], which answers on every platform: reading `/proc` instead answered
        /// "gone" on macOS for every process, so there these checks passed whether the CLI was killed or not.
        fn gone(&self, session: &str) -> bool {
            let Ok(pid) = std::fs::read_to_string(self.dir.path().join(format!("pid-{session}"))) else { return false };
            let pid = pid.trim().parse::<u32>().ok().and_then(crate::platform::ProcessId::from_u32).expect("the fake wrote its pid");
            crate::platform::PinnedProcess::open(pid).is_none()
        }
        fn starts(&self) -> Vec<String> {
            std::fs::read_to_string(self.dir.path().join("starts")).unwrap_or_default().lines().map(str::to_owned).collect()
        }
    }

    async fn until(what: &str, check: impl Fn() -> bool) {
        for _ in 0..200 {
            if check() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("timed out waiting for {what}");
    }

    #[tokio::test]
    async fn an_offer_is_kept_claimed_and_adopted_only_by_the_same_options() {
        let f = fake();
        let spares = Spares::new(LIMITS);
        let id = f.offer(&spares, "/p", "A");
        assert_eq!(f.offer(&spares, "/p", "A"), id, "the same options keep the waiting spare");
        until("the spare started", || f.starts().len() == 1).await;
        assert_eq!(spares.claim("/other"), None);
        assert_eq!(spares.claim("/p").as_deref(), Some(id.as_str()));
        assert_eq!(spares.claim("/p"), None, "a claimed spare is no one else's");
        let mut parked = spares.adopt(&id, "A").await.expect("the turn takes the process");
        assert!(!spares.holds(&id));
        // The process handed over is the live one the spare started.
        let control = parked.conn.controller();
        tokio::spawn(async move { control.request(serde_json::json!({"subtype": "die"}), false).await });
        assert!(matches!(idle_wait(&mut parked, std::future::pending::<Option<()>>()).await, Idle::Gone("stream_ended") | Idle::Tick));
        assert_eq!(f.starts(), vec![id]);
    }

    #[tokio::test]
    async fn other_options_replace_a_spare_or_make_its_turn_start_cold() {
        let f = fake();
        let spares = Spares::new(LIMITS);
        let a = f.offer(&spares, "/p", "A");
        let b = f.offer(&spares, "/p", "B");
        assert_ne!(a, b);
        assert!(!spares.holds(&a), "the spare with other options was replaced");
        // A may be closed before its process gets as far as logging its start; B is the one that must run.
        until("B started", || f.starts().contains(&b)).await;
        assert!(spares.adopt(&b, "C").await.is_none(), "a turn with other options starts cold");
        assert!(!spares.holds(&b), "and the spare it refused is gone");
        assert!(spares.adopt(&b, "B").await.is_none());
    }

    #[tokio::test]
    async fn a_spare_stuck_in_its_handshake_expires_is_evicted_and_never_holds_its_adopter() {
        let f = fake();
        let short = Limits { idle: Duration::from_millis(400), claimed: Duration::from_millis(400), max: 2 };
        // Expiry: nobody claims it, and its CLI never answers `initialize`.
        let spares = Spares::new(short);
        let a = f.offer_stalled(&spares, "/p", "A");
        until("A started", || f.starts().contains(&a)).await;
        until("A expired and its CLI killed", || !spares.holds(&a) && f.gone(&a)).await;
        // Adoption while starting is bounded by the claimed wait, then the turn starts cold and the CLI goes.
        let b = f.offer_stalled(&spares, "/q", "B");
        assert_eq!(spares.claim("/q").as_deref(), Some(b.as_str()));
        until("B started", || f.starts().contains(&b)).await;
        let adopted = tokio::time::timeout(Duration::from_secs(3), spares.adopt(&b, "B")).await;
        assert!(matches!(adopted, Ok(None)), "the adopter must get a cold start within the claimed wait, not wait on the handshake");
        until("B's CLI killed", || f.gone(&b)).await;
        // Eviction and replacement act on a starting spare at once, long before its own deadline.
        let long = Spares::new(Limits { idle: Duration::from_secs(600), claimed: Duration::from_secs(600), max: 1 });
        let c = f.offer_stalled(&long, "/r", "C");
        until("C started", || f.starts().contains(&c)).await;
        let d = f.offer_stalled(&long, "/s", "D");
        until("C evicted and its CLI killed", || !long.holds(&c) && f.gone(&c)).await;
        until("D started", || f.starts().contains(&d)).await;
        let e = f.offer_stalled(&long, "/s", "E");
        until("D replaced and its CLI killed", || !long.holds(&d) && f.gone(&d)).await;
        assert!(long.holds(&e));
    }

    #[tokio::test]
    async fn spares_are_capped_and_the_oldest_unclaimed_goes_first() {
        let f = fake();
        let spares = Spares::new(LIMITS);
        let one = f.offer(&spares, "/one", "A");
        let two = f.offer(&spares, "/two", "A");
        assert_eq!(spares.claim("/one").as_deref(), Some(one.as_str()));
        let three = f.offer(&spares, "/three", "A");
        assert!(spares.holds(&one), "a claimed spare goes last");
        assert!(!spares.holds(&two));
        assert!(spares.holds(&three));
    }

    #[tokio::test]
    async fn spares_expire_and_a_dead_one_is_dropped() {
        let f = fake();
        let spares = Spares::new(Limits { idle: Duration::from_millis(300), claimed: Duration::from_millis(600), max: 2 });
        let idle = f.offer(&spares, "/idle", "A");
        let claimed = f.offer(&spares, "/claimed", "A");
        spares.claim("/claimed");
        until("the idle spare expired", || !spares.holds(&idle)).await;
        assert!(spares.holds(&claimed), "a claimed spare waits longer");
        until("the claimed spare expired", || !spares.holds(&claimed)).await;

        // A spare whose CLI exits is forgotten at once, so no turn adopts a dead process.
        let dying = f.offer_with(&spares, "/dying", "A", true);
        until("it started", || f.starts().contains(&dying)).await;
        until("a spare whose CLI exited is dropped", || !spares.holds(&dying)).await;
        // So is one that never started (a broken MCP entry, a missing binary).
        let failing = spares.offer("/fail", "A", "fail-id".into(), async { Err(io::Error::other("no binary")) });
        until("a spare that failed to start is dropped", || !spares.holds(&failing)).await;
    }
}
