//! When a review runs by itself (ppm/154 phase B): a run graded rough or failed that a person started (from PPM or
//! Telegram) or by another chat (`session`), or a spec task's, is held for its chat; every later turn of that chat pushes the review back, so it runs
//! once the chat has been quiet for `idle_ms` and a correction sent after the run is part of what is reviewed. Held in
//! memory only: a restart drops the reviews waiting, which costs a lesson at most.

use super::runner::{self, Ask, Verdict};
use crate::Server;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

const IDLE_MS: i64 = 10 * 60 * 1000;

/// `PPM_RS_LEARN_IDLE_MS` shortens the wait for the e2e; anything else waits ten minutes.
pub(crate) fn idle_ms() -> i64 {
    std::env::var("PPM_RS_LEARN_IDLE_MS").ok().and_then(|v| v.parse().ok()).filter(|v: &i64| *v > 0).unwrap_or(IDLE_MS)
}

#[derive(Clone, Debug, PartialEq)]
struct Pending {
    project: String,
    run: Value,
    due: i64,
}

#[derive(Default)]
pub(crate) struct Queue(Mutex<HashMap<String, Pending>>);

static QUEUE: std::sync::LazyLock<Queue> = std::sync::LazyLock::new(Queue::default);

/// Whether this run is one a review may learn from.
pub(crate) fn qualifies(run: &Value) -> bool {
    matches!(run["grade"].as_str(), Some("rough" | "failed"))
        && (matches!(run["origin"].as_str(), Some("ws" | "telegram" | "session")) || run["spec"].is_object())
}

impl Queue {
    /// A turn of `session` finished (or was marked corrected): a qualifying run is held, replacing an older one; any
    /// turn pushes the chat's held review back.
    fn note(&self, session: &str, project: &str, run: &Value, now: i64, idle: i64) {
        let mut q = self.0.lock().unwrap();
        if qualifies(run) {
            q.insert(session.to_owned(), Pending { project: project.to_owned(), run: run.clone(), due: now + idle });
        } else if let Some(p) = q.get_mut(session) {
            p.due = p.due.max(now + idle);
        }
    }

    fn take_due(&self, now: i64) -> Vec<(String, Pending)> {
        let mut q = self.0.lock().unwrap();
        let due: Vec<String> = q.iter().filter(|(_, p)| p.due <= now).map(|(k, _)| k.clone()).collect();
        due.into_iter().filter_map(|k| q.remove(&k).map(|p| (k, p))).collect()
    }

    fn put_back(&self, session: String, mut p: Pending, due: i64) {
        p.due = due;
        self.0.lock().unwrap().entry(session).or_insert(p);
    }

    fn forget(&self, session: &str) {
        self.0.lock().unwrap().remove(session);
    }
}

pub(crate) fn note(session: &str, project: &str, run: &Value) {
    QUEUE.note(session, project, run, jiff::Timestamp::now().as_millisecond(), idle_ms());
}

/// A deleted chat has nothing left to review.
pub(crate) fn forget(session: &str) {
    QUEUE.forget(session);
}

/// The one timer: every few seconds, the reviews whose chat has been quiet long enough. A chat running a turn again is
/// put back; reviews run one at a time.
pub(crate) fn start(s: Server) {
    let tick = Duration::from_millis((idle_ms() / 4).clamp(200, 30_000) as u64);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(tick).await;
            let now = jiff::Timestamp::now().as_millisecond();
            for (session, p) in QUEUE.take_due(now) {
                if s.chats.live(&p.project, &session).is_some_and(|l| l.running || l.card) {
                    QUEUE.put_back(session, p, now + idle_ms());
                    continue;
                }
                let run = p.run.clone();
                let ask = Ask { session: session.clone(), project: p.project.clone(), run: p.run, manual: false };
                let verdict = runner::review(&s, crate::suggestions::live::claude_one_shot(s.clone()), ask).await;
                log_info!("learn", "session={session} review: {}", verdict.name());
                if let Verdict::Lesson(item) = verdict {
                    // Phase D4: saved on its own when auto-save is on and it qualifies (shown on the day's card with
                    // Undo); otherwise (phase D3) on the day's "Lessons today" card, unless that is switched off.
                    if super::auto_save::try_save(&s, &item, &run).await {
                        super::daily::refresh(&s).await;
                    } else {
                        super::daily::queue(&s, &item).await;
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn which_runs_are_reviewed() {
        assert!(qualifies(&json!({"grade": "rough", "origin": "ws"})));
        assert!(qualifies(&json!({"grade": "failed", "origin": "telegram"})));
        assert!(qualifies(&json!({"grade": "rough", "origin": "schedule", "spec": {"slug": "x"}})), "a spec task's run");
        // ppm/196: a turn another chat sent (the project manager, a session tool) is how most work is handed out.
        assert!(qualifies(&json!({"grade": "rough", "origin": "session"})));
        assert!(qualifies(&json!({"grade": "failed", "origin": "session"})));
        for skipped in [
            json!({"grade": "clean", "origin": "ws"}),
            json!({"grade": "clean", "origin": "session"}),
            json!({"grade": "cancelled", "origin": "ws"}),
            json!({"grade": "cancelled", "origin": "session"}),
            json!({"grade": "rough", "origin": "schedule"}),
            json!({"grade": "rough", "origin": "scheduler"}),
            json!({"grade": "rough", "origin": "watch"}),
            json!({"grade": "rough", "origin": "ppm_ui"}),
            json!({"grade": "rough", "origin": "extension"}),
        ] {
            assert!(!qualifies(&skipped), "{skipped}");
        }
    }

    #[test]
    fn a_later_turn_pushes_the_review_back_and_a_newer_rough_run_replaces_it() {
        let q = Queue::default();
        let rough = |n: i64| json!({"id": n, "grade": "rough", "origin": "ws"});
        q.note("c", "p", &rough(1), 0, 100);
        q.note("c", "p", &json!({"grade": "clean", "origin": "ws"}), 50, 100);
        assert!(q.take_due(100).is_empty(), "the clean turn at 50 moved it to 150");
        q.note("other", "p", &json!({"grade": "clean", "origin": "ws"}), 50, 100);
        q.note("c", "p", &rough(2), 60, 100);
        let due = q.take_due(160);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].1.run["id"], 2, "the newest rough run is the one reviewed");
        assert!(q.take_due(10_000).is_empty(), "taken once; a clean turn alone holds nothing");
        q.note("c", "p", &rough(3), 0, 100);
        q.forget("c");
        assert!(q.take_due(10_000).is_empty());
    }
}
