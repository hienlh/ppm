//! Starts the Assistant's wake machinery in production (`assistant-hub-startup.ts`): the wake queue with its real
//! dependencies, the watch service, restart news and the morning digest, in the reference's order (watch, restart
//! news, wake queue, digest) and stopped in reverse.
//!
//! Everything the services need from PPM is an adapter here over what the Rust server has today: the `settings` table
//! for the rows the reference keeps in its config (`assistant_wake_turns`, `server_run_log`, `assistant_restart_news`,
//! `assistant_digest_state`), the chat engine's `ChatControl` and lifecycle bus from `telegram::ports`, the
//! notification dispatcher for a watch's push. What the engine cannot give yet is named in `docs/p8-startup.md`
//! ("Gaps") and each is an explicit `None`, no-op or error here, never a guess.
use super::{
    digest::{self, AskOut, Cancel, Deps as DigestDeps, Digest, DigestSettings, Manager, RowState},
    digest_cards,
    restart_news::{self, RowStore, Scan, Scans, SourceDeps},
    sessions,
    telegram::ports::{self, ChatControl, Ports},
    wake::{TurnLog, WakeDeps, WakeQueue},
    watch::{self, WatchService},
};
use crate::{chat::socket, notifications, Server};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

/// What `/api/info` reports and a run of the server is recorded under.
pub const VERSION: &str = "0.26.48";

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn open(s: &Server) -> Result<Connection, String> {
    crate::storage::open_known(&s.home, Some(s.db_id)).map_err(|e| e.to_string())
}

/// One row of the `settings` table: a restart-news row, the run log, the wake-turn log or the digest's state.
struct Row {
    s: Server,
    key: &'static str,
}

impl Row {
    fn read(&self) -> Option<String> {
        open(&self.s).ok()?.query_row("SELECT value FROM settings WHERE key=?", [self.key], |r| r.get(0)).optional().ok().flatten()
    }
    fn write(&self, json: &str) {
        let saved = open(&self.s).and_then(|db| {
            db.execute("INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [self.key, json]).map_err(|e| e.to_string())
        });
        if let Err(e) = saved {
            eprintln!("[assistant-startup] could not save {}: {e}", self.key);
        }
    }
}

impl RowStore for Row {
    fn load(&self) -> Option<String> {
        self.read()
    }
    fn save(&self, json: &str) {
        self.write(json)
    }
}

impl TurnLog for Row {
    fn load(&self) -> Option<String> {
        self.read()
    }
    fn save(&self, json: &str) {
        self.write(json)
    }
}

fn row(s: &Server, key: &'static str) -> Row {
    Row { s: s.clone(), key }
}

/// The `assistant` settings row (null when unsaved).
fn assistant_settings(s: &Server) -> Result<Value, String> {
    let stored: Option<String> = open(s)?.query_row("SELECT value FROM settings WHERE key='assistant'", [], |r| r.get(0)).optional().map_err(|e| e.to_string())?;
    Ok(stored.and_then(|raw| serde_json::from_str(&raw).ok()).unwrap_or(Value::Null))
}

fn main_session(s: &Server) -> Option<String> {
    sessions::main_id(&open(s).ok()?).ok().flatten()
}

/// `codex` when a codex thread is behind the id, `claude` for any other chat the database knows, else nothing.
fn provider_of(s: &Server, id: &str) -> Option<String> {
    if let Some(p) = s.chats.session_live(id).and_then(|l| l.provider_id) {
        return Some(p);
    }
    let db = open(s).ok()?;
    let codex: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM codex_sessions WHERE id=?1 OR thread_id=?1)", [id], |r| r.get(0)).ok()?;
    if codex {
        return Some("codex".into());
    }
    if let Ok(Some(p)) = db.query_row("SELECT provider FROM assistant_sessions WHERE id=?1", [id], |r| r.get::<_, String>(0)).optional() {
        return Some(p);
    }
    let known: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM chat_sessions WHERE id=?1)", [id], |r| r.get(0)).ok()?;
    known.then(|| "claude".into())
}

fn title_of(s: &Server, id: &str) -> Option<String> {
    let db = open(s).ok()?;
    let named: Option<String> = db.query_row("SELECT title FROM session_titles WHERE session_id=?", [id], |r| r.get(0)).optional().ok()?;
    named.filter(|t| !t.is_empty()).or_else(|| db.query_row("SELECT title FROM chat_sessions WHERE id=?", [id], |r| r.get::<_, String>(0)).optional().ok().flatten().filter(|t| !t.is_empty()))
}

/// The Telegram chats bound to an Assistant session: where a watch's news also goes.
fn bound_chats(s: &Server, id: &str) -> Vec<String> {
    let Ok(db) = open(s) else { return vec![] };
    let Ok(mut stmt) = db.prepare("SELECT telegram_chat_id FROM assistant_telegram_bindings WHERE session_id=? ORDER BY updated_at") else { return vec![] };
    let rows = stmt.query_map([id], |r| r.get::<_, String>(0)).map(|rows| rows.flatten().collect()).unwrap_or_default();
    rows
}

/// Quiet hours now; a settings row that cannot be read counts as quiet, as the queue treats an `Err`.
fn quiet_now(s: &Server) -> Result<bool, String> {
    let settings = assistant_settings(s)?;
    Ok(super::quiet_hours::in_quiet(now_ms(), &super::quiet_hours::Quiet::from_settings(&settings), settings["timezone"].as_str()))
}

pub fn wake_deps(s: &Server, control: Arc<dyn ChatControl>) -> WakeDeps {
    let mut deps = WakeDeps::new(control, Arc::new(now_ms));
    let (p, c, q, w) = (s.clone(), s.clone(), s.clone(), s.clone());
    deps.provider = Arc::new(move |id| provider_of(&p, id));
    deps.canon = Arc::new(move |id| c.chats.assistant_canonical(id));
    deps.quiet = Arc::new(move || quiet_now(&q));
    deps.turn_log = Arc::new(row(s, "assistant_wake_turns"));
    deps.interrupt_waits = Arc::new(move |id| w.collab_waits.incoming(id, json!({"kind": "ppm", "queued": true})));
    deps
}

fn watch_deps(s: &Server, control: Arc<dyn ChatControl>) -> watch::Deps {
    let trace_home = s.home.clone();
    let (d, c, t, p, b, n) = (s.clone(), s.clone(), s.clone(), s.clone(), s.clone(), s.clone());
    watch::Deps {
        db: Arc::new(move || open(&d)),
        control,
        now: Arc::new(now_ms),
        canon: Arc::new(move |id| c.chats.assistant_canonical(id)),
        title: Arc::new(move |id| title_of(&t, id)),
        provider: Arc::new(move |id| provider_of(&p, id)),
        bound_chats: Arc::new(move |id| bound_chats(&b, id)),
        // A watch's push goes out as a `done` notification (`watch-push.ts`).
        notify: Arc::new(move |payload| {
            let s = n.clone();
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                rt.spawn(async move {
                    notifications::broadcast(&s, "done", payload, notifications::Options::default()).await;
                });
            }
        }),
        turn_end_since: Arc::new(move |id, since| crate::session_trace::turn_end_since(&trace_home, id, since).ok().flatten()),
        // `watch_decision` / `watch_reported` reach nobody until the Telegram relay listens for them.
        emit: Arc::new(|_, _| {}),
    }
}

fn digest_managers(s: &Server) -> Vec<Manager> {
    let Ok(db) = open(s) else { return vec![] };
    let Ok(mut stmt) = db.prepare(
        "SELECT m.project_key,coalesce(p.name,''),m.project_path,m.session_id,m.provider_id,m.digest,m.telegram_detail
           FROM manager_chats m LEFT JOIN projects p ON p.path=m.project_key ORDER BY m.assigned_at",
    ) else {
        return vec![];
    };
    let rows = stmt
        .query_map([], |r| {
            let (key, name, path): (String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
            let name = if name.is_empty() { path.rsplit('/').find(|p| !p.is_empty()).unwrap_or("").to_owned() } else { name };
            Ok(Manager { project_key: key, project_name: name, project_path: path, session_id: r.get(3)?, provider_id: r.get(4)?, digest: r.get(5)?, title_only: r.get::<_, String>(6)? == "title" })
        })
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default();
    rows
}

fn digest_deps(s: &Server) -> DigestDeps {
    let (st, ms, mn, cn, ex, cr, ask) = (s.clone(), s.clone(), s.clone(), s.clone(), s.clone(), s.clone(), s.clone());
    DigestDeps {
        clock: Arc::new(super::telegram::card_relay::SystemClock),
        settings: Arc::new(move || {
            let settings = assistant_settings(&st).unwrap_or(Value::Null);
            let d = &settings["digest"];
            (
                DigestSettings { enabled: d["enabled"].as_bool().unwrap_or(true), time: d["time"].as_str().unwrap_or("08:00").to_owned() },
                settings["timezone"].as_str().filter(|z| !z.is_empty()).map(str::to_owned),
            )
        }),
        managers: Arc::new(move || digest_managers(&ms)),
        main_session: Arc::new(move || main_session(&mn)),
        state: Arc::new(RowState(Arc::new(row(s, digest::DIGEST_STATE_ROW)))),
        // The ask goes into the manager chat as plain text. The reference adds the from-session block, provenance
        // `morning_digest` and priority `later`; none of the three exists in the engine's submit yet.
        deliver_ask: Arc::new(move |manager, _from| {
            let s = ask.clone();
            Box::pin(async move {
                let chat = socket::open_for_delivery(s, manager.project_name.clone(), manager.session_id.clone()).await.map_err(|e| e.1)?;
                let client_message_id = uuid::Uuid::new_v4().to_string();
                let queued = chat.submit(json!({"type": "message", "clientMessageId": client_message_id, "content": digest::digest_ask_text(false), "images": []})).map_err(|e| e.to_string())?;
                Ok(AskOut { client_message_id, started: !queued })
            })
        }),
        // Which turn an ask opened is told by the chat socket's `turn_started`; the engine publishes no such event, so
        // the digest only learns an ask was taken from the manager's `report_to_assistant` answer.
        on_turn_bound: Arc::new(|_hear| -> Cancel { Box::new(|| {}) }),
        existing_card: Arc::new(move |date| digest_cards::existing(&open(&ex)?, date).map_err(|e| e.to_string())),
        create_card: Arc::new(move |card| digest_cards::create(&mut open(&cr)?, &card, now_ms()).map_err(|e| e.to_string())),
        canonical: Arc::new(move |id| cn.chats.assistant_canonical(id)),
        waiting_tasks: None,
        resurfaced: None,
        voice_learned: None,
        journal_suggestions: None,
    }
}

/// Everything started, so `stop` can end it in reverse order.
pub struct Started {
    pub queue: WakeQueue,
    pub watch: WatchService,
    pub digest: Digest,
    /// What this run's start was recorded as, when it was recorded.
    pub start: Option<restart_news::ServerStart>,
    save_listener: Mutex<Option<super::save_listeners::Subscription>>,
}

static STARTED: Mutex<Option<Arc<Started>>> = Mutex::new(None);

pub fn started() -> Option<Arc<Started>> {
    STARTED.lock().unwrap().clone()
}

/// Records this run, queues its restart news, and starts the services. Calling it again replaces the first run's
/// services (a test restarts one server in one process); returns `None` when no chat engine is installed.
pub fn start(s: Server) -> Option<Arc<Started>> {
    let Ports { control, lifecycle } = ports::get()?;
    stop();

    let queue = WakeQueue::new(wake_deps(&s, control.clone()));
    let watch = WatchService::new(watch_deps(&s, control.clone()), queue.clone());

    // The run log and this start's news, before anything can ask for it.
    let now = now_ms();
    let given = restart_news::read_start_reason_env(|k| std::env::var(k).ok());
    let home = s.home.clone();
    let log = row(&s, restart_news::SERVER_RUN_LOG_ROW);
    let news_row = Arc::new(row(&s, restart_news::RESTART_NEWS_ROW));
    let enabled = {
        let s = s.clone();
        move || assistant_settings(&s).map(|a| a["restart_news"] != false).unwrap_or(true)
    };
    let start = restart_news::record_server_start(&log, now, std::process::id() as i64, VERSION, given.as_ref(), |previous| {
        restart_news::take_ordered_stop(&home, previous.pid, previous.started_at, now)
    });
    // The cut-off scans need the session trace (none yet): the news names the restart, not the chats it cut off.
    restart_news::queue_start(&start, &*news_row, &enabled, |_| Ok(Scans { cut_off: Scan::default(), background: Scan::default() }));

    // Order of the reference: watch, restart news, wake queue, digest.
    watch.start(lifecycle.subscribe());
    let (mn, cn, ms) = (s.clone(), s.clone(), s.clone());
    queue.add_source(restart_news::create_source(SourceDeps {
        store: news_row,
        main_session: Arc::new(move || main_session(&mn)),
        canonical: Arc::new(move |id| cn.chats.assistant_canonical(id)),
        managers: Arc::new(move || Ok(digest_managers(&ms).into_iter().map(|m| (m.project_name, m.session_id)).collect())),
        still_cut_off: None,
        task_output_probe: None,
        now: Arc::new(now_ms),
        enabled: Some(Arc::new(enabled)),
    }));
    queue.start(lifecycle.subscribe());

    let digest = Digest::new(digest_deps(&s));
    digest.start();
    let rearm = digest.clone();
    let subscription = s.assistant_saves.subscribe(move |before, after| {
        if before["digest"] != after["digest"] || before["timezone"] != after["timezone"] {
            rearm.rearm();
        }
    });

    stop_on_signals(s.clone());
    let started = Arc::new(Started { queue, watch, digest, start: Some(start), save_listener: Mutex::new(Some(subscription)) });
    *STARTED.lock().unwrap() = Some(started.clone());
    Some(started)
}

/// Stops what `start` started, in reverse order.
pub fn stop() {
    let Some(started) = STARTED.lock().unwrap().take() else { return };
    started.save_listener.lock().unwrap().take();
    started.digest.stop();
    started.queue.stop();
    started.watch.stop();
}

/// SIGTERM and SIGINT end the process the way the reference's shutdown does: the stop is written to the run log first
/// (`noteServerStop`), so the next start reads as a restart and not a crash. SIGKILL, a power cut and a panic leave no
/// stop behind, which is exactly how the next start tells them apart.
fn stop_on_signals(s: Server) {
    use tokio::signal::unix::{signal, SignalKind};
    tokio::spawn(async move {
        let (Ok(mut term), Ok(mut int)) = (signal(SignalKind::terminate()), signal(SignalKind::interrupt())) else {
            eprintln!("[assistant-startup] could not listen for SIGTERM; a stop will read as a crash");
            return;
        };
        let trigger = tokio::select! { _ = term.recv() => "SIGTERM", _ = int.recv() => "SIGINT" };
        record_clean_stop(&s, trigger);
        super::telegram::bridge::stop().await;
        stop();
        std::process::exit(0);
    });
}

/// A clean stop of this run (the reference's `noteServerStop`); a supervised stop is also told by the supervisor's
/// ordered-stop note.
pub fn record_clean_stop(s: &Server, trigger: &str) {
    if let Some(started) = started() {
        if let Some(run) = started.start.as_ref().map(|st| st.run.started_at) {
            restart_news::record_server_stop(&row(s, restart_news::SERVER_RUN_LOG_ROW), run, now_ms(), trigger);
        }
    }
}
