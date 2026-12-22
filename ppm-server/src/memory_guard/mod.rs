//! Server-side memory guard & always-on memory watchdog
//! (`src/services/memory-guard/memory-guard.service.ts` and `src/services/memory-watchdog.ts`).

pub(crate) mod alert;
pub(crate) mod config;
pub(crate) mod heavy_gate;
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
use config::{below_free_gb, memory_guard_settings, DEFAULT_MEMORY_WARN_FREE_GB};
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
            let project = d.wait.project_name.clone();
            let session = d.wait.session_id.clone();
            let provider = d.wait.provider_id.clone();
            let why = d.why.as_str();
            let asked = d.wait.free_gb;
            tokio::spawn(async move {
                let sent_at = jiff::Timestamp::now().as_millisecond();
                match crate::chat::socket::wake_for_memory(s.clone(), project.clone(), session.clone(), provider.clone(), msg)
                    .await
                {
                    Ok(queued) => {
                        log_info!("memory-guard", "session={session} woken ({why}) after waiting for {asked} GB free");
                        // Once the chat has it, the lifecycle hears of it, so a wake no turn ever answers is told to its
                        // manager (`sendMemoryWake`).
                        announce_memory_wake(&s, &session, why, asked, sent_at, queued, project, provider);
                    }
                    Err(e) => log_warn!("memory-guard", "session={session} could not be woken ({why}): {}",
                        e.1
                    ),
                }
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

/// The lifecycle's `woken` for a memory wake the chat now has.
#[allow(clippy::too_many_arguments)]
fn announce_memory_wake(s: &Server, session: &str, why: &str, asked: f64, sent_at: i64, queued: bool, project_name: String, provider_id: String) {
    let Some(ports) = crate::assistant::telegram::ports::get() else { return };
    let _ = ports.lifecycle.send(crate::assistant::telegram::ports::Lifecycle::Woken {
        session_id: s.chats.canonical_of(session),
        kind: crate::assistant::telegram::ports::WokenKind::Memory,
        detail: memory_wake_detail(why, asked),
        queued,
        sent_at: Some(sent_at),
        project_name,
        provider_id,
    });
}

/// What a memory wake says it was (`sendMemoryWake`): memory came back, or the wait ran out first.
fn memory_wake_detail(why: &str, asked: f64) -> String {
    let asked = if asked.fract() == 0.0 { format!("{}", asked as i64) } else { format!("{asked}") };
    if why == "free" {
        format!("memory came back ({asked} GB free asked)")
    } else {
        format!("its memory wait ran out ({asked} GB free asked)")
    }
}

/// `memory-guard-wake-announce.test.ts`, the line the wake carries (only a wake that reached the chat is announced: the
/// `Ok` arm of the send).
#[cfg(test)]
#[test]
fn a_memory_wake_says_whether_memory_came_back_or_the_wait_ran_out() {
    assert_eq!(memory_wake_detail("free", 12.0), "memory came back (12 GB free asked)");
    assert_eq!(memory_wake_detail("expired", 12.0), "its memory wait ran out (12 GB free asked)");
    assert_eq!(memory_wake_detail("free", 1.5), "memory came back (1.5 GB free asked)");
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
                        if commit.is_some_and(|c| below_free_gb(c.free_mb, DEFAULT_MEMORY_WARN_FREE_GB)) {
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
