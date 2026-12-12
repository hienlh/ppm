//! The chat alerts on a clock: lifecycle events are recorded as they come, and once a minute what is due is told — to
//! each project's manager through [`Teller`], and memory waits as news for the PPM Assistant.
use super::{
    alerts::{AlertDeps, ChatAlerts, MemoryWaitNews, TurnEnd},
    findings::{finding_key, Finding},
    teller::{Teller, TellerEnv},
    wake_debts::Wake,
};
use crate::{assistant::telegram::ports::Lifecycle, memory_guard::waits::MemoryWait};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};

/// Everything the runner reads and does, so a test replays it on a fake clock.
pub(crate) trait Env: AlertDeps + TellerEnv + Send + Sync {
    fn now(&self) -> i64;
    /// The chats waiting for free memory now.
    fn memory_waits(&self) -> Vec<MemoryWait>;
    /// Free commit in MB now; `None` when it cannot be read.
    fn free_mb(&self) -> Option<i64>;
    /// Lines of news for the PPM Assistant's main session.
    fn tell_assistant(&self, news: Vec<MemoryWaitNews>);
}

pub(crate) struct Runner {
    env: Arc<dyn Env>,
    alerts: Mutex<ChatAlerts>,
    /// Held for a whole tick: a tick that finds the previous one still telling does nothing.
    teller: tokio::sync::Mutex<Teller>,
}

impl Runner {
    pub(crate) fn new(env: Arc<dyn Env>) -> Arc<Self> {
        Arc::new(Self { env, alerts: Mutex::default(), teller: tokio::sync::Mutex::default() })
    }

    /// Records what one lifecycle event says about a chat; nothing is told from here.
    pub(crate) fn on_event(&self, event: &Lifecycle) {
        // The stream is most of the traffic and says nothing the alerts keep.
        if matches!(event, Lifecycle::Stream { .. }) {
            return;
        }
        let env = &*self.env;
        let now = env.now();
        let mut alerts = self.alerts.lock().unwrap_or_else(|e| e.into_inner());
        match event {
            Lifecycle::TurnEnded { session_id, outcome, error, cancelled_by, turn_still_running, stop, .. } => alerts.turn_ended(
                env,
                now,
                &TurnEnd {
                    session_id,
                    outcome,
                    error: error.as_deref(),
                    cancelled_by: cancelled_by.as_deref(),
                    turn_still_running: *turn_still_running,
                    stop: stop.as_ref(),
                },
            ),
            Lifecycle::UserMessage { session_id, .. } => alerts.user_message(env, session_id),
            Lifecycle::Woken { session_id, by, detail, queued, sent_at, .. } => {
                alerts.woken(env, now, session_id, &Wake { kind: *by, detail, queued: *queued, sent_at: *sent_at })
            }
            Lifecycle::ApprovalShown { session_id, .. } => alerts.card_shown(env, session_id),
            Lifecycle::Migrated { old_session_id, new_session_id } => alerts.migrated(old_session_id, new_session_id),
            _ => {}
        }
    }

    /// Tells what is due now. Never fails: a project whose manager could not be told is asked again at the next tick.
    pub(crate) async fn tick(&self) {
        let Ok(mut teller) = self.teller.try_lock() else { return };
        let env = &*self.env;
        let now = env.now();
        let waits = env.memory_waits();
        let (findings, news) = {
            let mut alerts = self.alerts.lock().unwrap_or_else(|e| e.into_inner());
            alerts.collect(env, now, &waits, &mut || env.free_mb())
        };
        if !news.is_empty() {
            env.tell_assistant(news);
        }
        // A finding no longer due (its chat moved on) is not asked about again.
        let keys: HashSet<String> = findings.iter().map(finding_key).collect();
        teller.retry.retain(|k, _| keys.contains(k));
        let mut projects: Vec<(String, Vec<Finding>)> = Vec::new();
        for f in findings {
            match projects.iter_mut().find(|(key, _)| *key == f.project_key) {
                Some((_, list)) => list.push(f),
                None => projects.push((f.project_key.clone(), vec![f])),
            }
        }
        let told = |f: &Finding| self.alerts.lock().unwrap_or_else(|e| e.into_inner()).told(f);
        for (key, list) in projects {
            teller.tell(env, &key, list, &told).await;
        }
    }
}
