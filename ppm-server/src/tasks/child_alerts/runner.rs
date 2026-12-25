//! The chat alerts on a clock: lifecycle events are recorded as they come, and once a minute what is due is told — to
//! each project's manager through [`Teller`], and memory waits as news for the PPM Assistant. The same tick sends
//! PPM's own wakes of quiet chats (ppm/371): stall wakes ([`super::stall_wakes`]) and wait chains
//! ([`super::wait_chains`]).
use super::{
    alerts::{AlertDeps, ChatAlerts, MemoryWaitNews, TurnEnd},
    findings::{cleaned_detail, finding_key, Finding, FindingState},
    stall_wakes::{ChatFacts, StallAction, StallWakes},
    teller::{Teller, TellerEnv},
    wait_chains::WaitChains,
    wake_debts::Wake,
    wake_settings::WakeSettings,
};
use crate::{
    assistant::telegram::ports::{BoxFut, Lifecycle, Outcome},
    chat::background_wake::{record, WakeRecord},
    memory_guard::waits::MemoryWait,
};
use serde_json::{json, Value};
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
    /// `ai.stall_wake_minutes` and `ai.wait_chain_wake_minutes`; off unless an environment reads them.
    fn wake_settings(&self) -> WakeSettings {
        WakeSettings::off()
    }
    /// What PPM's own wakes need to know of a chat now; `None` for a chat PPM does not know.
    fn chat_facts(&self, _session_id: &str) -> Option<ChatFacts> {
        None
    }
    /// Puts PPM's note into a chat behind any running turn: whether it waits behind one (`Ok(true)`).
    fn wake_chat(&self, _session_id: &str, _project_name: &str, _text: String) -> BoxFut<Result<bool, String>> {
        Box::pin(async { Err("no chat engine".to_owned()) })
    }
}

/// PPM's own wakes of quiet chats.
#[derive(Default)]
struct OwnWakes {
    stalls: StallWakes,
    chains: WaitChains,
    /// What the managers must hear of these wakes and have not heard yet: given to the teller every tick until it
    /// tells them (a busy manager is asked again, then gets a card), as the alerts' own findings are.
    untold: Vec<Finding>,
}

pub(crate) struct Runner {
    env: Arc<dyn Env>,
    alerts: Mutex<ChatAlerts>,
    wakes: Mutex<OwnWakes>,
    /// Held for a whole tick: a tick that finds the previous one still telling does nothing.
    teller: tokio::sync::Mutex<Teller>,
}

impl Runner {
    pub(crate) fn new(env: Arc<dyn Env>) -> Arc<Self> {
        Arc::new(Self { env, alerts: Mutex::default(), wakes: Mutex::default(), teller: tokio::sync::Mutex::default() })
    }

    /// Records what one lifecycle event says about a chat; nothing is told from here.
    pub(crate) fn on_event(&self, event: &Lifecycle) {
        // The stream is most of the traffic and says nothing the alerts keep.
        if matches!(event, Lifecycle::Stream { .. }) {
            return;
        }
        let env = &*self.env;
        let now = env.now();
        self.on_own_wakes(event, now);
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

    /// The lifecycle listener missed events: wakes whose answer may have been among them are not told
    /// ([`super::wake_debts::WakeDebts::lagged`]). Returns how many were dropped.
    pub(crate) fn on_lagged(&self) -> usize {
        let env = &*self.env;
        self.alerts.lock().unwrap_or_else(|e| e.into_inner()).lagged(env)
    }

    fn on_own_wakes(&self, event: &Lifecycle, now: i64) {
        let env = &*self.env;
        let mut w = self.wakes.lock().unwrap_or_else(|e| e.into_inner());
        match event {
            Lifecycle::TurnEnded { session_id, outcome, cancelled_by, turn_still_running, final_text, origin, stop, .. } => {
                let id = env.resolve(session_id);
                let stopped = cancelled_by.is_some() || *outcome == Outcome::Stopped;
                let failed = *outcome == Outcome::Failed;
                // A turn stopped for want of an account under its caps waits for one: held, not failed (ppm/481).
                let held = failed && stop.as_ref().is_some_and(|s| s["subtype"] == crate::accounts::usage_caps::STOP_SUBTYPE);
                if held {
                    w.stalls.turn_held(&id, now, *turn_still_running);
                } else {
                    w.stalls.turn_ended(&id, now, *turn_still_running, stopped, failed, final_text.as_deref(), origin.as_deref());
                }
                w.chains.turn_ended(&id, now, *turn_still_running, stopped || failed);
            }
            Lifecycle::UserMessage { session_id, text, origin, .. } => {
                let id = env.resolve(session_id);
                w.stalls.message(&id, text, origin, now);
                w.chains.message(&id);
            }
            Lifecycle::Woken { session_id, .. } => w.stalls.woken(&env.resolve(session_id)),
            Lifecycle::Migrated { old_session_id, new_session_id } => {
                w.stalls.migrated(old_session_id, new_session_id);
                w.chains.migrated(old_session_id, new_session_id);
            }
            _ => {}
        }
    }

    /// A chat stopped at an account's usage cap that no other account could take (ppm/481), said directly because the
    /// lifecycle does not carry every such stop: its manager is told, and the chat stays on the stall watch.
    pub(crate) fn on_account_held(&self, session_id: &str, reason: &str) {
        let env = &*self.env;
        let (id, now) = (env.resolve(session_id), env.now());
        self.wakes.lock().unwrap_or_else(|e| e.into_inner()).stalls.turn_held(&id, now, false);
        self.alerts.lock().unwrap_or_else(|e| e.into_inner()).held_by_account(env, now, session_id, reason);
    }

    /// One chat wrote to another through `send_to_session` (`wait`: it blocks for the answer).
    pub(crate) fn on_send(&self, from: &str, to: &str, text: &str, wait: bool) {
        let env = &*self.env;
        let (from, to, now) = (env.resolve(from), env.resolve(to), env.now());
        self.wakes.lock().unwrap_or_else(|e| e.into_inner()).chains.sent(&from, &to, text, wait, now);
    }

    /// The chats PPM watches now, for the Assistant's `background_work`.
    pub(crate) fn watch_snapshot(&self) -> Vec<Value> {
        let w = self.wakes.lock().unwrap_or_else(|e| e.into_inner());
        let mut rows: Vec<Value> = w
            .stalls
            .watched()
            .into_iter()
            .map(|(id, since, promise, streak)| json!({"kind": "stall", "sessionId": id, "quietSince": since, "promise": promise, "stallWakesInARow": streak}))
            .collect();
        rows.extend(w.chains.open().into_iter().map(|(from, to, at)| json!({"kind": "wait_chain", "sessionId": to, "waiter": from, "since": at})));
        rows
    }

    /// Tells what is due now. Never fails: a project whose manager could not be told is asked again at the next tick.
    pub(crate) async fn tick(&self) {
        let Ok(mut teller) = self.teller.try_lock() else { return };
        let env = &*self.env;
        let now = env.now();
        let waits = env.memory_waits();
        let (mut findings, news) = {
            let mut alerts = self.alerts.lock().unwrap_or_else(|e| e.into_inner());
            alerts.collect(env, now, &waits, &mut || env.free_mb())
        };
        if !news.is_empty() {
            env.tell_assistant(news);
        }
        let fresh = self.own_wakes(now).await;
        {
            let mut w = self.wakes.lock().unwrap_or_else(|e| e.into_inner());
            for f in fresh {
                let key = finding_key(&f);
                w.untold.retain(|u| finding_key(u) != key);
                w.untold.push(f);
            }
            findings.extend(w.untold.iter().cloned());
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
        let told = |f: &Finding| {
            self.alerts.lock().unwrap_or_else(|e| e.into_inner()).told(f);
            let key = finding_key(f);
            self.wakes.lock().unwrap_or_else(|e| e.into_inner()).untold.retain(|u| finding_key(u) != key);
        };
        for (key, list) in projects {
            teller.tell(env, &key, list, &told).await;
        }
    }

    /// Sends the stall and wait-chain wakes that are due, and returns what the managers must hear of them.
    async fn own_wakes(&self, now: i64) -> Vec<Finding> {
        let env = &*self.env;
        let settings = env.wake_settings();
        if settings.stall_minutes == 0 && settings.wait_chain_minutes == 0 {
            return Vec::new();
        }
        let facts = |id: &str| env.chat_facts(id);
        let title = |id: &str| env.chat_facts(id).and_then(|f| f.title);
        let (stalls, chains) = {
            let mut w = self.wakes.lock().unwrap_or_else(|e| e.into_inner());
            (w.stalls.due(now, settings.stall_minutes, &facts), w.chains.due(now, settings.wait_chain_minutes, &facts, &title))
        };
        let mut findings = Vec::new();
        for action in stalls {
            match action {
                StallAction::Wake { session_id, project_name, text, reason, .. } => {
                    let outcome = env.wake_chat(&session_id, &project_name, text).await;
                    log_wake(&session_id, "stall", reason, outcome);
                }
                StallAction::TellOwner { session_id, facts, reason, since } => {
                    // The chat that opened it hears of it, unless that is the manager: the manager hears through its wake.
                    match facts.parent.clone().filter(|p| facts.manager.as_ref() != Some(p)) {
                        Some(parent) => {
                            let chat = chat_words(&session_id, facts.title.as_deref());
                            let text = format!(
                                "[PPM] This message was written by PPM, not by a person. Reason: a chat you opened stalled. Chat {chat} {reason}. Look with session_status / read_session_turns and nudge it with send_to_session."
                            );
                            let outcome = env.wake_chat(&parent, &facts.project_name, text).await;
                            log_wake(&parent, "owner_told", format!("about stalled chat {session_id}"), outcome);
                        }
                        None => findings.extend(self.finding(&session_id, FindingState::Stalled, reason, since)),
                    }
                }
            }
        }
        for wake in chains {
            let outcome = env.wake_chat(&wake.session_id, &wake.project_name, wake.text.clone()).await;
            let delivered = outcome.is_ok();
            log_wake(&wake.session_id, "wait_chain", wake.reason.clone(), outcome);
            // The waiter's manager hears of it once; a waiter that is the manager gets its answer from the chat itself.
            if delivered && wake.facts.manager.as_deref() != Some(wake.waiter.as_str()) {
                findings.extend(self.finding(&wake.session_id, FindingState::WaitChain, wake.reason, wake.since));
            }
        }
        findings
    }

    /// A finding about `session_id` for its manager, when the manager handed that chat work.
    fn finding(&self, session_id: &str, state: FindingState, reason: String, since: i64) -> Option<Finding> {
        let t = self.env.target(session_id).filter(|t| t.managed)?;
        Some(Finding {
            task: t.task,
            project_key: t.project_key,
            session_id: session_id.to_owned(),
            chat_title: t.chat_title,
            state,
            reason: cleaned_detail(&reason, 300),
            since,
            quoted: vec![],
        })
    }
}

fn chat_words(id: &str, title: Option<&str>) -> String {
    match title {
        Some(t) => format!("\"{}\" ({id})", cleaned_detail(t, 100)),
        None => id.to_owned(),
    }
}

fn log_wake(session_id: &str, kind: &'static str, reason: String, outcome: Result<bool, String>) {
    let outcome = match outcome {
        Ok(true) => "queued".to_owned(),
        Ok(false) => "delivered".to_owned(),
        Err(e) => format!("failed: {e}"),
    };
    log_info!("ppm-tasks", "session={session_id} {kind} wake {outcome}");
    record(WakeRecord { at: jiff::Timestamp::now().as_millisecond(), session_id: session_id.to_owned(), kind, reason, outcome });
}
