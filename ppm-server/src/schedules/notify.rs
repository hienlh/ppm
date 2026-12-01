//! What a finished prompt run tells the notification dispatcher (`notifyRunFinished`): a `schedule`
//! event with the schedule's name, status, output or error, cost and ids. Queued, not awaited to
//! delivery: the dispatcher may hold it for the notification delay, and which channels are on is its
//! call, not this run's.
use super::{store, view};
use crate::{api, notifications, Server};
use serde_json::Value;

pub fn run_finished(s: &Server, schedule: &Value, status: &str, output: &str, error: Option<&str>, cost: Option<f64>) {
    let (s, schedule, status) = (s.clone(), schedule.clone(), status.to_owned());
    let duration = cost.map(|c| format!(" · ${c:.4}")).unwrap_or_default();
    let body = if status == "error" {
        format!("Failed: {}", utf16_prefix(error.unwrap_or("unknown error"), 300))
    } else {
        let shown = utf16_prefix(output, 500);
        format!("{}{duration}", if shown.is_empty() { "(no output)" } else { &shown })
    };
    tokio::spawn(async move {
        let (id, path) = (schedule["id"].as_i64().unwrap_or(0), schedule["project_path"].as_str().unwrap_or("").to_owned());
        // The run's own chat is named on the schedule once it started one.
        let found = api::db(s.clone(), move |db| {
            let session = store::get(db, id)?.and_then(|r| r["session_id"].as_str().map(str::to_owned));
            Ok((session, view::resolve_project(db, &path).map(|(n, _)| n)))
        })
        .await;
        let (session, project) = found.unwrap_or((None, None));
        let payload = notifications::Payload {
            title: format!("Schedule: {} — {status}", schedule["name"].as_str().unwrap_or("")),
            body,
            project: project.unwrap_or_default(),
            session_id: session.or_else(|| schedule["session_id"].as_str().map(str::to_owned)).unwrap_or_default(),
            schedule_id: Some(id.to_string()),
            ..Default::default()
        };
        notifications::broadcast(&s, "schedule", payload, Default::default()).await;
    });
}

/// `String.prototype.slice(0, n)`: the first `n` UTF-16 units.
fn utf16_prefix(text: &str, n: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().take(n).collect();
    String::from_utf16_lossy(&units)
}
