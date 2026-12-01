//! Watch Antigravity's `.system_generated/tasks` and `.system_generated/messages`
//! between turns so PPM continues automatically when a background task reports back.
//! Mirrors `src/providers/antigravity/background-task-watch.ts`.

use regex::Regex;
use serde_json::Value;
use std::collections::HashSet;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::oneshot;

pub const AUTO_CONTINUE_PROMPT: &str =
    "A background task you started has finished. Continue from where you left off.";
pub const OUT_OF_TURN_CONTINUE_PROMPT: &str = "Continue from where you left off.";
pub const OUT_OF_TURN_SETTLE_MS: u64 = 1_000;
pub const OUT_OF_TURN_MAX_EVENTS: usize = 5_000;

const POLL_MS: u64 = 2_000;
const MAX_WATCH_MS: u64 = 4 * 60 * 60 * 1_000;
const MTIME_SLACK_MS: i64 = 2_000;
const MAX_MESSAGE_BYTES: u64 = 64 * 1024;

pub struct BackgroundTaskWatch {
    rx: oneshot::Receiver<()>,
    handle: tokio::task::JoinHandle<()>,
}

impl BackgroundTaskWatch {
    /// Wait until a background task reports back (or the watch expires).
    pub async fn wait(&mut self) -> bool {
        (&mut self.rx).await.is_ok()
    }
}

impl Drop for BackgroundTaskWatch {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

fn system_time_ms(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn started_tasks(system_dir: &Path, since_ms: i64) -> HashSet<String> {
    static TASK_LOG_RE: OnceLock<Regex> = OnceLock::new();
    let re = TASK_LOG_RE.get_or_init(|| Regex::new(r"^(task-\d+)\.log$").unwrap());
    let mut out = HashSet::new();
    let dir = system_dir.join("tasks");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(caps) = re.captures(name_str) else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let Ok(mtime) = meta.modified() else {
            continue;
        };
        if system_time_ms(mtime) >= since_ms - MTIME_SLACK_MS {
            out.insert(caps[1].to_owned());
        }
    }
    out
}

fn reporting_task(messages_dir: &Path, name: &str, conversation_id: &str) -> Option<String> {
    static TASK_NAME_RE: OnceLock<Regex> = OnceLock::new();
    let re = TASK_NAME_RE.get_or_init(|| Regex::new(r"^task-\d+$").unwrap());
    if !name.ends_with(".json") || name == "read.json" {
        return None;
    }
    let path = messages_dir.join(name);
    let file = File::open(&path).ok()?;
    let mut buf = String::new();
    file.take(MAX_MESSAGE_BYTES).read_to_string(&mut buf).ok()?;
    let msg: Value = serde_json::from_str(&buf).ok()?;
    let sender = msg.get("sender").and_then(Value::as_str)?;
    let prefix = format!("{conversation_id}/");
    let task = sender.strip_prefix(&prefix)?;
    re.is_match(task).then(|| task.to_owned())
}

fn list_message_files(messages_dir: &Path) -> Vec<String> {
    std::fs::read_dir(messages_dir)
        .ok()
        .map(|it| {
            it.flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default()
}

/// Start watching for any background task started since `since_ms` that has not reported back yet.
/// Returns `None` when no unreported background task is running.
pub fn watch_background_tasks(
    system_dir: PathBuf,
    conversation_id: String,
    since_ms: i64,
    poll_ms: Option<u64>,
) -> Option<BackgroundTaskWatch> {
    let messages_dir = system_dir.join("messages");
    let mut pending = started_tasks(&system_dir, since_ms);
    if pending.is_empty() {
        return None;
    }
    let mut seen = HashSet::new();
    for name in list_message_files(&messages_dir) {
        if let Some(task) = reporting_task(&messages_dir, &name, &conversation_id) {
            pending.remove(&task);
        }
        seen.insert(name);
    }
    if pending.is_empty() {
        return None;
    }

    let (tx, rx) = oneshot::channel();
    let period = Duration::from_millis(poll_ms.unwrap_or(POLL_MS).max(20));
    let deadline = tokio::time::Instant::now() + Duration::from_millis(MAX_WATCH_MS);
    let handle = tokio::spawn(async move {
        let mut interval = tokio::time::interval(period);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        interval.tick().await; // skip immediate tick
        loop {
            interval.tick().await;
            if tokio::time::Instant::now() >= deadline {
                return;
            }
            for name in list_message_files(&messages_dir) {
                if !seen.insert(name.clone()) {
                    continue;
                }
                if let Some(task) = reporting_task(&messages_dir, &name, &conversation_id) {
                    if pending.contains(&task) {
                        let _ = tx.send(());
                        return;
                    }
                }
            }
        }
    });
    Some(BackgroundTaskWatch { rx, handle })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fires_when_pending_task_reports() {
        let dir = tempfile::tempdir().unwrap();
        let sys = dir.path().join(".system_generated");
        std::fs::create_dir_all(sys.join("tasks")).unwrap();
        std::fs::create_dir_all(sys.join("messages")).unwrap();
        let since = jiff::Timestamp::now().as_millisecond();
        std::fs::write(sys.join("tasks/task-1.log"), "running\n").unwrap();

        let mut watch = watch_background_tasks(sys.clone(), "conv-1".into(), since, Some(30))
            .expect("should watch unreported task");
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            std::fs::write(
                sys.join("messages/m1.json"),
                r#"{"sender":"conv-1/task-1","content":"done"}"#,
            )
            .unwrap();
        });
        let fired = tokio::time::timeout(Duration::from_secs(2), watch.wait())
            .await
            .unwrap();
        assert!(fired);
    }
}
