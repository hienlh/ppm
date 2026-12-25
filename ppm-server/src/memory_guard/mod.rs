//! Server-side memory guard & always-on memory watchdog
//! (`src/services/memory-guard/memory-guard.service.ts` and `src/services/memory-watchdog.ts`).

pub(crate) mod alert;
pub(crate) mod config;
pub(crate) mod heavy_gate;
pub(crate) mod heavy_git_hooks;
pub(crate) mod heavy_kind;
pub(crate) mod heavy_python_ml;
pub(crate) mod heavy_queue;
pub(crate) mod idle_release;
pub(crate) mod pulse;
pub(crate) mod supervisor;
pub(crate) mod waits;

use crate::{
    api,
    metrics::{describe_commit, read_system_commit},
    notifications::{broadcast, Options, Payload},
    Server,
};
use alert::{low_memory_message, next_alert_level, AlertLevel, GrowthChatInfo, LowMemoryFacts};
use config::{below_free_gb, memory_guard_settings, note_machine_limit_mb, scaled_floors_gb};
use idle_release::pressure_of;
use pulse::{
    build_pulse_sample, fastest_growth, prune_pulses, summarize_descendants, write_pulse,
    PulseChat, PulseSample, MAX_SAMPLES,
};
use rusqlite::OptionalExtension;
use serde_json::Value;
use std::{
    collections::{HashSet, VecDeque},
    time::Duration,
};
use waits::memory_wake_message;

const WATCH_INTERVAL_MS: u64 = 60_000;
const LOW_MEMORY_INTERVAL_MS: u64 = 15_000;

pub struct MemoryGuard {
    level: AlertLevel,
    recent: VecDeque<PulseSample>,
}

impl Default for MemoryGuard {
    fn default() -> Self {
        Self {
            level: AlertLevel::Ok,
            recent: VecDeque::with_capacity(MAX_SAMPLES + 1),
        }
    }
}

impl MemoryGuard {
    pub async fn on_pulse(&mut self, server: &Server, sample: PulseSample) {
        self.recent.push_back(sample.clone());
        while self.recent.len() > MAX_SAMPLES {
            self.recent.pop_front();
        }
        // The floors the user has not set scale with the machine, so its size is noted before they are read.
        if let Some(c) = &sample.commit {
            note_machine_limit_mb(c.limit_mb);
        }
        let settings = api::db(server.clone(), |db| {
            let raw: Option<String> = db
                .query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get(0))
                .optional()?;
            let ai: Value =
                serde_json::from_str(raw.as_deref().unwrap_or("{}")).unwrap_or(Value::Null);
            Ok(memory_guard_settings(&ai))
        })
        .await
        .unwrap_or_default();

        let free_mb = sample.commit.as_ref().map(|c| c.free_mb);
        // The heavy-job queue notes this reading against each job it holds memory for, and drops leases held too long.
        server.memory_heavy_gate.pulse(free_mb);
        let pressure = pressure_of(free_mb, &settings);
        if pressure != idle_release::MemoryPressure::None {
            server.references.close_idle();
        }
        let now_ms = jiff::Timestamp::now().as_millisecond();

        // Wake waiting chats before releasing idle subprocesses so a freshly woken chat is spared.
        let wakes = server.memory_waits.take_wakes(free_mb, now_ms);
        for d in wakes {
            let msg = memory_wake_message(&d, free_mb);
            let s = server.clone();
            tokio::spawn(async move {
                let sent_at = jiff::Timestamp::now().as_millisecond();
                let sent = crate::chat::socket::wake_for_memory(
                    s.clone(),
                    d.wait.project_name.clone(),
                    d.wait.session_id.clone(),
                    d.wait.provider_id.clone(),
                    msg,
                );
                let publish = |event| {
                    if let Some(ports) = crate::assistant::telegram::ports::get() {
                        let _ = ports.lifecycle.send(event);
                    }
                };
                send_memory_wake(sent, &d, |id| s.chats.canonical_of(id), sent_at, publish).await;
            });
        }

        let released = server.chats.release_quiet_subprocesses(
            server,
            settings.idle_cli_release_minutes,
            pressure,
            &server.memory_waits,
            now_ms,
        );

        let Some(commit) = sample.commit else {
            return;
        };
        let (next_level, should_notify) =
            next_alert_level(self.level, commit.free_mb, settings.warn_free_gb, settings.block_free_gb);
        self.level = next_level;
        if !should_notify || next_level == AlertLevel::Ok {
            return;
        }

        let recent_slice: Vec<PulseSample> = self.recent.iter().cloned().collect();
        let growth = fastest_growth(&recent_slice);
        let growth_chat = match growth.as_ref().and_then(|g| g.session.clone()) {
            Some(sid) => chat_info(server, sid).await,
            None => None,
        };

        let (title, body) = low_memory_message(&LowMemoryFacts {
            free_mb: commit.free_mb,
            limit_mb: commit.limit_mb,
            level: next_level,
            block_gb: settings.block_free_gb,
            growth: growth.as_ref(),
            growth_chat: growth_chat.as_ref(),
            mcp_servers: sample.mcp_servers,
            released: released.len(),
        });
        let sys_commit = crate::metrics::SystemCommit {
            free_mb: commit.free_mb,
            limit_mb: commit.limit_mb,
        };
        log_warn!("memory-guard", "{title} ({}) — {body}",
            describe_commit(&sys_commit)
        );
        let payload = Payload {
            title,
            body,
            project: growth_chat
                .as_ref()
                .and_then(|c| c.project.clone())
                .unwrap_or_default(),
            session_id: growth
                .as_ref()
                .and_then(|g| g.session.clone())
                .unwrap_or_default(),
            ..Default::default()
        };
        let s = server.clone();
        tokio::spawn(async move {
            broadcast(
                &s,
                "memory",
                payload,
                Options {
                    own_key: Some("memory-low".into()),
                    ..Default::default()
                },
            )
            .await;
        });
    }
}

/// Waits for a woken chat's message to go in (`sent`: true when it waits behind a running turn) and, once the chat has
/// it, says so with `publish` (`Woken`, under the id the chat goes by now), so a wake no turn ever answers is told to its
/// manager. A message that did not reach the chat is only logged.
pub(crate) async fn send_memory_wake(
    sent: impl std::future::Future<Output = Result<bool, api::Failure>>,
    d: &waits::WakeDecision,
    canon: impl Fn(&str) -> String,
    sent_at: i64,
    publish: impl Fn(crate::assistant::telegram::ports::Lifecycle),
) {
    let w = &d.wait;
    let why = d.why.as_str();
    match sent.await {
        Ok(queued) => {
            log_info!("memory-guard", "session={} woken ({why}) after waiting for {} GB free", w.session_id, w.free_gb);
            let asked = config::fmt_gb_number(w.free_gb);
            let detail = match d.why {
                waits::WakeWhy::Free => format!("memory came back ({asked} GB free asked)"),
                waits::WakeWhy::Expired => format!("its memory wait ran out ({asked} GB free asked)"),
            };
            // Listed by the PPM Assistant's `background_work` tool with PPM's other wakes (ppm/371).
            crate::chat::background_wake::record(crate::chat::background_wake::WakeRecord {
                at: sent_at,
                session_id: canon(&w.session_id),
                kind: "memory",
                reason: detail.clone(),
                outcome: if queued { "queued" } else { "delivered" }.into(),
            });
            publish(crate::assistant::telegram::ports::Lifecycle::Woken {
                session_id: canon(&w.session_id),
                by: crate::assistant::telegram::ports::WokenBy::Memory,
                detail,
                queued,
                sent_at: Some(sent_at),
            });
        }
        Err(e) => log_warn!("memory-guard", "session={} could not be woken ({why}): {}", w.session_id, e.1),
    }
}

#[cfg(test)]
mod wake_announce_tests {
    use super::*;
    use crate::assistant::telegram::ports::{Lifecycle, WokenBy};
    use std::sync::Mutex;
    use waits::{MemoryWait, WakeDecision, WakeWhy};

    fn decision(why: WakeWhy) -> WakeDecision {
        WakeDecision {
            why,
            wait: MemoryWait { session_id: "child-chat-1".into(), project_name: "demo".into(), provider_id: "claude".into(), free_gb: 12.0, note: None, since: 0, expires_at: 1 },
        }
    }

    async fn heard_after(answer: Result<bool, api::Failure>, why: WakeWhy) -> Vec<Lifecycle> {
        let heard = Mutex::new(Vec::new());
        send_memory_wake(async { answer }, &decision(why), |_| "child-chat-2".to_owned(), 1234, |e| heard.lock().unwrap().push(e)).await;
        heard.into_inner().unwrap()
    }

    #[tokio::test]
    async fn a_wake_that_reached_the_chat_is_said_under_the_id_the_chat_goes_by_now() {
        let heard = heard_after(Ok(false), WakeWhy::Free).await;
        assert_eq!(heard.len(), 1);
        let Lifecycle::Woken { session_id, by, detail, queued, sent_at } = &heard[0] else { panic!("{heard:?}") };
        assert_eq!(session_id, "child-chat-2");
        assert_eq!(*by, WokenBy::Memory);
        assert_eq!(detail, "memory came back (12 GB free asked)");
        assert!(!queued);
        assert_eq!(*sent_at, Some(1234));
    }

    #[tokio::test]
    async fn says_when_it_waits_behind_a_running_turn_and_when_the_wait_ran_out_instead() {
        let heard = heard_after(Ok(true), WakeWhy::Expired).await;
        let Lifecycle::Woken { detail, queued, .. } = &heard[0] else { panic!("{heard:?}") };
        assert!(queued);
        assert_eq!(detail, "its memory wait ran out (12 GB free asked)");
    }

    #[tokio::test]
    async fn a_wake_that_did_not_reach_the_chat_is_not_said() {
        assert!(heard_after(Err(api::bad("no such chat")), WakeWhy::Free).await.is_empty());
    }
}

/// A chat's title and project for messages that name it.
pub(crate) async fn chat_info(server: &Server, sid: String) -> Option<GrowthChatInfo> {
    api::db(server.clone(), move |db| {
        let title: Option<String> = db
            .query_row(
                "SELECT title FROM session_titles WHERE session_id=?1",
                [&sid],
                |r| r.get(0),
            )
            .optional()?
            .or_else(|| {
                db.query_row(
                    "SELECT title FROM chat_sessions WHERE id=?1 AND title <> 'New Chat'",
                    [&sid],
                    |r| r.get(0),
                )
                .optional()
                .ok()
                .flatten()
            });
        let project: Option<String> = db
            .query_row(
                "SELECT coalesce(project,CASE WHEN id IN (SELECT id FROM internal_chats) THEN '__internal__' ELSE '__assistant__' END) FROM chat_sessions WHERE id=?1",
                [&sid],
                |r| r.get(0),
            )
            .optional()?;
        Ok(Some(GrowthChatInfo { title, project }))
    })
    .await
    .ok()
    .flatten()
}

fn watchdog_interval_override_ms() -> Option<u64> {
    std::env::var("PPM_MEM_WATCHDOG_INTERVAL_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&ms| ms >= 50)
}

/// Starts the server's always-on memory watchdog + `MemoryGuard` background task.
pub fn start(server: Server) {
    tokio::spawn(async move {
        let pid = std::process::id();
        let override_ms = watchdog_interval_override_ms();
        let mut next_delay_ms = override_ms.unwrap_or(WATCH_INTERVAL_MS);
        let mut pruned = false;
        let mut guard = MemoryGuard::default();

        loop {
            tokio::time::sleep(Duration::from_millis(next_delay_ms)).await;
            let home = (*server.home).clone();
            let tracker = server.spawn_tracker.clone();
            let scrubber = server.vault.scrubber.clone();
            let do_prune = !pruned;
            pruned = true;
            let tick = tokio::task::spawn_blocking(move || {
                let commit = read_system_commit();
                let tree = summarize_descendants(pid, &tracker, 8);
                // The chats' commands by their slices: the process tree above leaves them out (ppm/107).
                let chats: Vec<PulseChat> = crate::chat_session_processes::chat_memory_usage(&scrubber)
                    .iter()
                    .filter(|s| s.populated)
                    .take(8)
                    .map(PulseChat::from_usage)
                    .collect();
                let now_ms = jiff::Timestamp::now().as_millisecond();
                let sample = build_pulse_sample(now_ms, commit, tree, chats);
                write_pulse(&home, pid, sample.clone());
                if do_prune {
                    prune_pulses(&home, &HashSet::from([pid]), now_ms);
                }
                (commit, sample)
            })
            .await;

            if let Ok((commit, sample)) = tick {
                next_delay_ms = match override_ms {
                    Some(ms) => ms,
                    None => {
                        if commit.is_some_and(|c| below_free_gb(c.free_mb, scaled_floors_gb(Some(c.limit_mb)).0)) {
                            LOW_MEMORY_INTERVAL_MS
                        } else {
                            WATCH_INTERVAL_MS
                        }
                    }
                };
                guard.on_pulse(&server, sample).await;
            }
        }
    });
}
