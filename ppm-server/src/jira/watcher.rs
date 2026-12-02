//! Background Jira watcher polling timers, manual pulls, and rate-limit pauses.
use super::client::{search_issues, DEFAULT_FIELDS};
use super::db;
use crate::{api, Server};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::AbortHandle;

pub const INTERVAL_MIN_MS: i64 = 30_000;
pub const INTERVAL_MAX_MS: i64 = 3_600_000;
const RATE_LIMIT_PAUSE_SECS: u64 = 300;

pub fn clamp_interval(ms: i64) -> i64 {
    ms.clamp(INTERVAL_MIN_MS, INTERVAL_MAX_MS)
}

#[derive(Clone, Default)]
pub struct JiraWatcherManager {
    timers: Arc<Mutex<HashMap<i64, AbortHandle>>>,
}

impl JiraWatcherManager {
    pub async fn start_all(&self, s: Server) {
        let Ok(watchers) = api::db(s.clone(), |c| db::get_all_enabled_watchers(c)).await else {
            return;
        };
        for w in watchers {
            self.start_watcher(s.clone(), w.id, w.interval_ms);
        }
    }

    pub fn start_watcher(&self, s: Server, watcher_id: i64, interval_ms: i64) {
        self.stop_watcher(watcher_id);
        let interval = Duration::from_millis(clamp_interval(interval_ms) as u64);
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let handle = rt
            .spawn(async move {
                let mut ticker = tokio::time::interval(interval);
                ticker.tick().await; // skip immediate first tick (matches JS setInterval)
                loop {
                    ticker.tick().await;
                    let _ = poll_watcher(&s, watcher_id, "auto").await;
                }
            })
            .abort_handle();
        self.timers.lock().unwrap().insert(watcher_id, handle);
    }

    pub fn stop_watcher(&self, watcher_id: i64) {
        if let Some(h) = self.timers.lock().unwrap().remove(&watcher_id) {
            h.abort();
        }
    }

    pub fn stop_many(&self, watcher_ids: &[i64]) {
        let mut map = self.timers.lock().unwrap();
        for id in watcher_ids {
            if let Some(h) = map.remove(id) {
                h.abort();
            }
        }
    }

    pub fn pause_config_watchers(&self, s: Server, config_id: i64) {
        let mgr = self.clone();
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        rt.spawn(async move {
            let Ok(watchers) = api::db(s.clone(), move |c| {
                let all = db::get_watchers_by_config_id(c, config_id)?;
                Ok(all
                    .into_iter()
                    .filter(|w| w.enabled)
                    .map(|w| w.id)
                    .collect::<Vec<_>>())
            })
            .await
            else {
                return;
            };
            mgr.stop_many(&watchers);
            tokio::time::sleep(Duration::from_secs(RATE_LIMIT_PAUSE_SECS)).await;
            for wid in watchers {
                if let Ok(Some(row)) =
                    api::db(s.clone(), move |c| db::get_watcher_by_id(c, wid)).await
                {
                    if row.enabled {
                        mgr.start_watcher(s.clone(), row.id, row.interval_ms);
                    }
                }
            }
        });
    }
}

pub async fn poll_watcher(s: &Server, watcher_id: i64, source: &str) -> Result<usize, String> {
    let home = s.home.clone();
    let loaded = api::db(s.clone(), move |c| {
        let Some(watcher) = db::get_watcher_by_id(c, watcher_id)? else {
            return Ok(None);
        };
        let creds = db::get_decrypted_credentials(c, &home, watcher.jira_config_id);
        Ok(Some((watcher, creds)))
    })
    .await
    .map_err(|e| e.1)?;

    let Some((watcher, creds_opt)) = loaded else {
        return Ok(0);
    };
    let Some(creds) = creds_opt else {
        return Ok(0);
    };

    let rl_state = s.jira.rate_limits.get(&creds.base_url);
    if let Some(paused) = rl_state.paused_until_ms {
        if chrono::Utc::now().timestamp_millis() < paused {
            return Ok(0);
        }
    }

    let is_first_poll = watcher.last_polled_at.is_none();
    if is_first_poll && source == "auto" {
        match search_issues(&s.jira.rate_limits, &creds, &watcher.jql, DEFAULT_FIELDS, 50, None)
            .await
        {
            Ok(_) => {
                let _ = api::db(s.clone(), move |c| {
                    c.execute(
                        "UPDATE jira_watchers SET last_polled_at = datetime('now') WHERE id = ?1",
                        [watcher_id],
                    )?;
                    Ok(())
                })
                .await;
                return Ok(0);
            }
            Err(e) => {
                if e.status == 429 {
                    s.jira
                        .watchers
                        .pause_config_watchers(s.clone(), watcher.jira_config_id);
                }
                return Err(e.message);
            }
        }
    }

    let response = match search_issues(
        &s.jira.rate_limits,
        &creds,
        &watcher.jql,
        DEFAULT_FIELDS,
        50,
        None,
    )
    .await
    {
        Ok(v) => v,
        Err(e) => {
            if e.status == 429 {
                s.jira
                    .watchers
                    .pause_config_watchers(s.clone(), watcher.jira_config_id);
            }
            return Err(e.message);
        }
    };

    let issues = response["issues"].as_array().cloned().unwrap_or_default();
    let src_owned = source.to_string();
    let wid = watcher.id;
    let inserted = api::db(s.clone(), move |c| {
        let mut created = Vec::new();
        for issue in &issues {
            let Some(key) = issue["key"].as_str() else {
                continue;
            };
            let summary = issue["fields"]["summary"].as_str();
            let updated = issue["fields"]["updated"].as_str();
            let (was_inserted, rid) =
                db::insert_result(c, Some(wid), key, summary, updated, "watcher", &src_owned)?;
            if was_inserted {
                if let Some(id) = rid {
                    created.push((id, key.to_owned(), summary.unwrap_or("").to_owned()));
                }
            }
        }
        c.execute(
            "UPDATE jira_watchers SET last_polled_at = datetime('now') WHERE id = ?1",
            [wid],
        )?;
        Ok(created)
    })
    .await
    .map_err(|e| e.1)?;

    let new_count = inserted.len();
    if watcher.mode == "notify" {
        for (_, key, summary) in &inserted {
            let srv = s.clone();
            let payload = crate::notifications::Payload {
                title: format!("Jira: {key}"),
                body: summary.clone(),
                project: String::new(),
                session_id: String::new(),
                ..Default::default()
            };
            tokio::spawn(async move {
                let _ = crate::notifications::broadcast(
                    &srv,
                    "jira",
                    payload,
                    crate::notifications::Options::default(),
                )
                .await;
            });
        }
    }
    if watcher.mode == "debug" && source == "auto" && !inserted.is_empty() && new_count <= 5 {
        for (rid, _, _) in inserted {
            let _ = s.jira.debug.enqueue(s, rid, None).await;
        }
    }
    Ok(new_count)
}
