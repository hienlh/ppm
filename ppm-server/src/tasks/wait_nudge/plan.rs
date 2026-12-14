//! Which tasks waiting on the user to remind their manager about, and what to say. Pure: the runner reads the tasks
//! and the reminders so far, and records what it told.
use crate::tasks::waiting_on_me::WaitingTask;
use std::collections::{HashMap, HashSet};

pub(crate) const DAY_MS: i64 = 86_400_000;
/// A task with nothing in front of the user is first mentioned to its manager after this long.
pub(crate) const FIRST_AFTER_MS: i64 = 3 * DAY_MS;
/// And a second and last time (two reminders per wait) after this long, at least [`SECOND_GAP_MS`] after the first.
pub(crate) const SECOND_AFTER_MS: i64 = 10 * DAY_MS;
pub(crate) const SECOND_GAP_MS: i64 = 7 * DAY_MS;
/// Tasks named in one wake; the rest wait for the next day, oldest first.
pub(crate) const MAX_PER_WAKE: usize = 10;

/// What was told about one task so far.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Told {
    pub nudges: i64,
    pub last_at: i64,
    pub waiting_key: String,
}

/// The wait a count belongs to: its status and when it began. A different key is a new wait.
pub(crate) fn waiting_key(t: &WaitingTask) -> String {
    format!("{}|{}", t.status_id, t.waited_since.map_or_else(String::new, |w| w.to_string()))
}

/// One task to mention, and which reminder this is (1 or 2).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Item {
    pub task: WaitingTask,
    pub nudge: i64,
}

/// One project's reminder: the tasks named, and how many more qualified.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ProjectNudge {
    pub project_key: String,
    pub project: String,
    pub items: Vec<Item>,
    pub more: usize,
}

/// The reminder this task is due for now, if any. A task already covered, with no known start, waiting less than
/// [`FIRST_AFTER_MS`], due later (by date or time: that is a wait with an appointment) or told twice gets none.
pub(crate) fn due_nudge(t: &WaitingTask, told: Option<&Told>, now: i64, today: &str) -> Option<i64> {
    if t.covered {
        return None;
    }
    let since = t.waited_since?;
    let waited = now - since;
    if t.due_date.as_deref().is_some_and(|d| d >= today) || t.due_at_ms.is_some_and(|at| at > now) {
        return None;
    }
    let key = waiting_key(t);
    let (count, last_at) = match told {
        Some(told) if told.waiting_key == key => (told.nudges, told.last_at),
        _ => (0, 0),
    };
    match count {
        0 if waited >= FIRST_AFTER_MS => Some(1),
        1 if waited >= SECOND_AFTER_MS && now - last_at >= SECOND_GAP_MS => Some(2),
        // Told twice: from here on the task only shows in chats_attention and the digest.
        _ => None,
    }
}

/// Every project's reminder due now. `tasks` come oldest wait first; a project already reminded today
/// (`reminded_today`) is skipped whole.
pub(crate) fn plan(
    tasks: &[WaitingTask],
    told: &HashMap<String, Told>,
    reminded_today: &HashSet<String>,
    now: i64,
    today: &str,
) -> Vec<ProjectNudge> {
    let mut out: Vec<ProjectNudge> = Vec::new();
    for t in tasks {
        if reminded_today.contains(&t.project_key) {
            continue;
        }
        let Some(nudge) = due_nudge(t, told.get(&t.id), now, today) else { continue };
        let i = match out.iter().position(|p| p.project_key == t.project_key) {
            Some(i) => i,
            None => {
                out.push(ProjectNudge { project_key: t.project_key.clone(), project: t.project.clone(), items: vec![], more: 0 });
                out.len() - 1
            }
        };
        let p = &mut out[i];
        if p.items.len() < MAX_PER_WAKE {
            p.items.push(Item { task: t.clone(), nudge });
        } else {
            p.more += 1;
        }
    }
    out
}

fn days(ms: i64) -> String {
    let d = (ms / DAY_MS).max(1);
    format!("{d} day{}", if d == 1 { "" } else { "s" })
}

fn title(t: &WaitingTask) -> String {
    let one: String = t.title.split_whitespace().collect::<Vec<_>>().join(" ");
    let units: Vec<u16> = one.encode_utf16().collect();
    if units.len() > 120 {
        format!("{}…", String::from_utf16_lossy(&units[..119]))
    } else {
        one
    }
}

fn task_line(item: &Item, now: i64) -> String {
    let t = &item.task;
    let waited = t.waited_since.map(|s| days(now - s)).unwrap_or_default();
    let again = if item.nudge > 1 { " (second and last reminder)" } else { "" };
    let chat = if t.working_session_id.is_some() { "" } else { ", no working chat" };
    let due = t.due_date.as_deref().map(|d| format!(", overdue since {d}")).unwrap_or_default();
    format!("- {} \"{}\" — waiting on the user for {waited}{due}{chat}{again}", t.reference(), title(t))
}

/// The lines of the wake: each task, how to settle one, and how many more there are.
pub(crate) fn wake_lines(p: &ProjectNudge, now: i64) -> Vec<String> {
    let mut lines: Vec<String> = p.items.iter().map(|i| task_line(i, now)).collect();
    if p.more > 0 {
        lines.push(format!("- …and {} more like these: call ppm_task_list with person=me", p.more));
    }
    lines.push(
        "Each is marked as waiting on the user, but no card or decision is in front of them, so nobody is answering it. For each one, do one of:"
            .into(),
    );
    lines.push("- if the user really has to decide or check something, ask with report_to_assistant and task=<ref>, so the card is tied to the task;".into());
    lines.push("- if it waits on someone else, or on nobody, change waiting_on with ppm_task_update;".into());
    lines.push("- if it is finished or no longer needed, close it.".into());
    lines.push("Ask about several of these in one card rather than one card per task. PPM reminds you about a task at most twice.".into());
    lines
}

/// The card that says the same to the user when the manager cannot be woken: its title and body.
pub(crate) fn card_text(p: &ProjectNudge, why: &str, now: i64) -> (String, String) {
    let n = p.items.len() + p.more;
    let title = format!(
        "{n} task{} in {} wait{} on you with no card",
        if n == 1 { "" } else { "s" },
        p.project,
        if n == 1 { "s" } else { "" }
    );
    let mut body: Vec<String> = p.items.iter().map(|i| task_line(i, now).replacen("waiting on the user", "waiting on you", 1)).collect();
    if p.more > 0 {
        body.push(format!("- …and {} more", p.more));
    }
    body.push(String::new());
    body.push(format!("{why} Each of these is marked as waiting on you. Open the task to answer it, change who it waits on, or close it."));
    (title, body.join("\n"))
}
