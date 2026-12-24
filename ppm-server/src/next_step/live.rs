//! The one live next-step service, wired to the running server: the tool records into it, the greeting reads
//! [`for_greeting`], the Telegram bridge listens to its news.
use super::service::{FallbackSource, Service};
use super::FallbackSettings;
use crate::assistant::telegram::ports;
use crate::suggestions::budget::{local_day, Budget, BudgetStore, FileStore};
use crate::{api, Server};
use rusqlite::OptionalExtension;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

static SERVICE: Mutex<Option<Arc<Service>>> = Mutex::new(None);

/// The running service, or `None` before the server started it (CLI, most tests).
pub(crate) fn service() -> Option<Arc<Service>> {
    SERVICE.lock().unwrap().clone()
}

pub(crate) fn budget_path(s: &Server) -> PathBuf {
    s.home.join("next-step").join("budget.json")
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

fn stored_ai(db: &rusqlite::Connection) -> rusqlite::Result<Value> {
    let raw: Option<String> = db.query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get(0)).optional()?;
    Ok(raw.and_then(|r| serde_json::from_str(&r).ok()).unwrap_or(Value::Null))
}

pub(crate) async fn fallback_settings(s: &Server) -> FallbackSettings {
    api::db(s.clone(), |db| Ok(stored_ai(db)?)).await.map(|ai| super::fallback_from_ai(&ai)).unwrap_or_default()
}

/// Whether Telegram gets the box's buttons: the `next_step` switch for a box the AI asked for, the fallback's for the
/// fallback's (`None` when the database cannot be read). Read outside a request.
pub(crate) fn telegram_on(s: &Server, source: &str) -> bool {
    let Ok(db) = crate::storage::open_known(&s.home, Some(s.db_id)) else { return false };
    let Ok(ai) = stored_ai(&db) else { return false };
    if source == "fallback" {
        super::fallback_from_ai(&ai).enabled
    } else {
        crate::tab_tools::tool_on(&ai, super::TOOL)
    }
}

pub(crate) fn spent_today(s: &Server) -> f64 {
    // Read from the store, so it is right in any process (as `suggestions::runtime::spent_today`).
    FileStore(budget_path(s)).load().filter(|st| st.day == local_day(now_ms())).map_or(0.0, |st| st.spent_usd)
}

/// Starts the service once; later calls return the running one.
pub(crate) fn start(s: Server) -> Arc<Service> {
    let mut slot = SERVICE.lock().unwrap();
    if let Some(running) = slot.as_ref() {
        return running.clone();
    }
    let now: super::service::Clock = Arc::new(now_ms);
    let budget = Budget::new(Arc::new(FileStore(budget_path(&s))), now.clone());
    let read = s.clone();
    let fallback: FallbackSource = Arc::new(move || {
        let s = read.clone();
        Box::pin(async move { fallback_settings(&s).await })
    });
    // The next-message suggestions' port on this server: the same live facts, scrubber and one-shot runners.
    let svc = Service::new(crate::suggestions::runtime::live_port(&s), fallback, budget, now, Arc::new(|| uuid::Uuid::new_v4().to_string()));
    *slot = Some(svc.clone());
    drop(slot);
    if let Some(p) = ports::get() {
        let (svc, mut rx) = (svc.clone(), p.lifecycle.subscribe());
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(event) => svc.on_event(&event).await,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        log_warn!("next-step", "missed {n} chat events");
                        svc.lagged();
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                }
            }
        });
    }
    svc
}

/// The box a (re)connecting browser should show, only while the chat is idle.
pub(crate) fn for_greeting(session_id: &str, idle: bool) -> Value {
    if !idle {
        return Value::Null;
    }
    service().and_then(|svc| svc.current(session_id)).map_or(Value::Null, |s| s.to_json())
}
