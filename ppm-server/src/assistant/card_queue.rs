//! One decision card of a series in front of the user at a time.
//!
//! Managers often send several cards about one matter at once ("mục 1/8" … "mục 8/8", or five cards about one task in
//! three minutes). The user answers them one by one anyway, and a card read while seven others of the same matter wait
//! is harder to answer than one read alone. So a `needs_decision` card whose series already has a card waiting — the
//! same task (`aboutTask`), or the same numbered run in its title — is held here instead of filed. When that card
//! leaves Waiting on you (answered, pressed, withdrawn, replaced, expired), the next card of the series is filed through
//! the ordinary report path, at once: the user's answer goes to the manager straight away as always, and the next card
//! does not wait for the manager to finish acting on it.
//!
//! When several series free up at once, the card of the most pressing task goes first (task urgency, then importance,
//! then age); within one series cards keep the order the manager sent them. Urgent cards and cards that replace an
//! earlier one (`supersedes`) are never held. Off when the user turns off Settings → PPM Assistant → "Show me one card
//! of a matter at a time" (`assistant.card_queue`); turning it off files everything held.
use super::card_lint::series_position;
use crate::{api, Server};
use rusqlite::{params, Connection};
use serde_json::{json, Map, Value};
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;

/// The settings key, under the Assistant's settings.
pub const SETTING: &str = "card_queue";
/// A held card nobody let through in this long is dropped rather than shown days late: the matter has moved on.
pub const STALE_MS: i64 = 72 * 60 * 60_000;
/// How often the queue is looked at even without a card change (a card that expired without an announcement).
const TICK: Duration = Duration::from_secs(30);

/// Whether the user left the queue on (default on: it is how every user sees a series, not one user's rule).
pub fn enabled(assistant_settings: &Value) -> bool {
    assistant_settings[SETTING].as_bool().unwrap_or(true)
}

/// The part of a numbered title before its counter, lowercased: "#508 mục 6/8: tailnet" → "#508 mục".
fn series_stem(title: &str, n: u32, total: u32) -> Option<String> {
    let counter = regex::Regex::new(&format!(r"{n}\s*/\s*{total}")).ok()?;
    let at = counter.find(title)?.start();
    let stem = title[..at].trim_end_matches(|c: char| c.is_whitespace() || "([·:-–—".contains(c));
    Some(stem.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" "))
}

/// The series a card belongs to: its task when it names one, else its numbered run (per manager chat). `None`: the
/// card stands alone.
pub fn series_key(project_key: &str, session_id: &str, title: &str, task_id: Option<&str>) -> Option<String> {
    if let Some(task) = task_id.filter(|t| !t.is_empty()) {
        return Some(format!("task\n{project_key}\n{task}"));
    }
    let (n, total) = series_position(title)?;
    let stem = series_stem(title, n, total)?;
    Some(format!("series\n{session_id}\n{stem}\n{total}"))
}

/// The open decision card of this series, as (id, title), if one waits.
fn open_in_series(db: &Connection, project_key: &str, key: &str) -> rusqlite::Result<Option<(String, String)>> {
    let mut stmt = db.prepare(
        "SELECT id, session_id, title, json_extract(payload_json,'$.aboutTask.taskId') FROM assistant_cards
         WHERE status='open' AND kind='needs_decision' AND project_key=?1 ORDER BY created_at",
    )?;
    let rows = stmt.query_map(params![project_key], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?))
    })?;
    for row in rows {
        let (id, session, title, task) = row?;
        if series_key(project_key, session.as_deref().unwrap_or(""), &title, task.as_deref()).as_deref() == Some(key) {
            return Ok(Some((id, title)));
        }
    }
    Ok(None)
}

fn pending_in_series(db: &Connection, key: &str) -> rusqlite::Result<i64> {
    db.query_row("SELECT count(*) FROM assistant_card_queue WHERE series=?1 AND released_at IS NULL", params![key], |r| r.get(0))
}

/// What becomes of a report: filed now, or held behind the series' waiting card.
#[derive(Debug, PartialEq)]
pub enum Decision {
    File,
    /// Held: `position` in line (1 = next), behind the card titled `behind`.
    Hold { key: String, position: i64, behind: String },
}

/// Whether this report is held. `task_id` is the task its `task` names, when the user allows `task` at all.
pub fn decide(
    db: &Connection,
    assistant_settings: &Value,
    project_key: &str,
    session_id: &str,
    args: &Map<String, Value>,
    task_id: Option<&str>,
) -> rusqlite::Result<Decision> {
    let kind = args.get("kind").and_then(Value::as_str).unwrap_or("");
    if !enabled(assistant_settings) || kind != "needs_decision" || args.contains_key("supersedes") {
        return Ok(Decision::File);
    }
    let title = args.get("title").and_then(Value::as_str).unwrap_or("");
    let Some(key) = series_key(project_key, session_id, title, task_id) else { return Ok(Decision::File) };
    let pending = pending_in_series(db, &key)?;
    let open = open_in_series(db, project_key, &key)?;
    if open.is_none() && pending == 0 {
        return Ok(Decision::File);
    }
    let behind = match open {
        Some((_, title)) => title,
        None => db.query_row(
            "SELECT title FROM assistant_card_queue WHERE series=?1 AND released_at IS NULL ORDER BY created_at DESC, rowid DESC LIMIT 1",
            params![key],
            |r| r.get(0),
        )?,
    };
    Ok(Decision::Hold { key, position: pending + 1, behind })
}

/// Holds a checked report; returns the row's id.
pub fn enqueue(db: &Connection, key: &str, project_key: &str, session_id: &str, task_id: Option<&str>, args: &Map<String, Value>, now: i64) -> rusqlite::Result<String> {
    let id = format!("q-{}", uuid::Uuid::new_v4());
    let title = args.get("title").and_then(Value::as_str).unwrap_or("");
    db.execute(
        "INSERT INTO assistant_card_queue(id,project_key,session_id,series,task_id,title,args_json,created_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![id, project_key, session_id, key, task_id, title, Value::Object(args.clone()).to_string(), now],
    )?;
    Ok(id)
}

/// What the manager is told about a held card.
pub fn held_answer(id: &str, position: i64, behind: &str) -> String {
    let place = if position == 1 { "next in line".to_owned() } else { format!("number {position} in line") };
    json!({
        "queued": true,
        "queueId": id,
        "position": position,
        "note": format!(
            "Not shown yet: the user sees one card of a matter at a time. This card is {place} behind \"{behind}\" and goes to them by itself as soon as they answer that card or it leaves Waiting on you (withdrawn, replaced, expired). Their answer to each card reaches you the moment they give it: act on it at once, without waiting for the rest. A card held more than 72 hours is dropped as stale."
        ),
    })
    .to_string()
}

/// A held report let through, to be filed.
#[derive(Debug, Clone, PartialEq)]
pub struct Released {
    pub id: String,
    pub session_id: String,
    pub args: Value,
}

/// Rank for releasing: (urgency, importance), lower first; a card with no task counts as today / should.
fn rank(priority: &Value) -> (u8, u8) {
    let urgency = match priority["urgency"].as_str() {
        Some("now") => 0,
        Some("week") => 2,
        Some("later") => 3,
        _ => 1,
    };
    let importance = match priority["importance"].as_str() {
        Some("must") => 0,
        Some("nice") => 2,
        _ => 1,
    };
    (urgency, importance)
}

/// Whether the duplicate guard (`report_duplicates`) will ask the manager what this card is to one already waiting:
/// replace it, update it, or a different matter. Such a card is filed, not held, so that question still comes; the
/// queue holds what the guard lets through (a card marked `distinct`, or one that looks like no waiting card).
pub fn guard_would_ask(
    db: &Connection,
    assistant_settings: &Value,
    project_key: &str,
    args: &Map<String, Value>,
    task_id: Option<&str>,
    withdraw_enabled: bool,
) -> rusqlite::Result<bool> {
    use super::report_duplicates as dup;
    if !withdraw_enabled || !dup::enabled(assistant_settings) || args.get("distinct") == Some(&json!(true)) {
        return Ok(false);
    }
    let Some(class) = dup::class_of("needs_decision") else { return Ok(false) };
    let task = task_id.map(|id| json!({"taskId": id, "ref": ""}));
    let title = args.get("title").and_then(Value::as_str).unwrap_or("");
    let new = dup::NewCard { class, title, task: task.as_ref(), chat: None };
    let open = super::report_tools::open_cards_of_manager(db, project_key, None)?;
    Ok(!dup::find_related(&open, &new, dup::title_threshold(assistant_settings)).is_empty())
}

/// Holds a decision card behind its series' waiting card, when it belongs to one. Returns the manager's answer when it
/// was held, `None` to file it now. Fails open: a card the queue could not read or write is filed.
pub(crate) async fn hold_if_series(
    s: &Server,
    project_key: &str,
    session_id: &str,
    args: &Map<String, Value>,
    task_allowed: bool,
    assistant_settings: &Value,
) -> Option<String> {
    if !enabled(assistant_settings) || args.get("kind").and_then(Value::as_str) != Some("needs_decision") {
        return None;
    }
    let (project_key, session_id, args, settings) = (project_key.to_owned(), session_id.to_owned(), args.clone(), assistant_settings.clone());
    let now = jiff::Timestamp::now().as_millisecond();
    let held = api::db(s.clone(), move |db| {
        // `task` is only honoured when the user allows it; otherwise filing refuses the card and it must not be held.
        let task_id = match (task_allowed, args.get("task").and_then(Value::as_str)) {
            (true, Some(task)) => super::card_user_said::task_id(db, &project_key, task)?,
            _ => None,
        };
        if guard_would_ask(db, &settings, &project_key, &args, task_id.as_deref(), task_allowed)? {
            return Ok(None);
        }
        Ok(match decide(db, &settings, &project_key, &session_id, &args, task_id.as_deref())? {
            Decision::File => None,
            Decision::Hold { key, position, behind } => {
                let id = enqueue(db, &key, &project_key, &session_id, task_id.as_deref(), &args, now)?;
                Some(held_answer(&id, position, &behind))
            }
        })
    })
    .await;
    held.unwrap_or_else(|e| {
        log_warn!("assistant-cards", "could not check the card series queue, card filed: {}", e.1);
        None
    })
}

/// Takes every held report that may go now: the oldest of each series whose open card is gone (or every held report
/// when the queue is off), most pressing first. Each is marked released here, so a report is never let through twice.
/// Stale ones are dropped. `today` is the local date (`YYYY-MM-DD`) the task urgency is read for.
pub fn claim_due(db: &Connection, queue_on: bool, now: i64, today: &str) -> rusqlite::Result<Vec<Released>> {
    let stale = db.execute(
        "UPDATE assistant_card_queue SET released_at=?1, outcome='dropped: stale' WHERE released_at IS NULL AND created_at<?2",
        params![now, now - STALE_MS],
    )?;
    if stale > 0 {
        log_warn!("assistant-cards", "dropped {stale} held decision card(s) older than 72 hours");
    }
    let mut stmt = db.prepare(
        "SELECT q.id, q.project_key, q.session_id, q.series, q.task_id, q.args_json, q.created_at FROM assistant_card_queue q
         WHERE q.released_at IS NULL ORDER BY q.created_at, q.rowid",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, String>(5)?, r.get::<_, i64>(6)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut seen = std::collections::HashSet::new();
    let mut due = Vec::new();
    for (id, project_key, session_id, series, task_id, args, created_at) in rows {
        if queue_on {
            // Only the oldest of a series may go, and only once its open card is gone.
            if !seen.insert(series.clone()) || open_in_series(db, &project_key, &series)?.is_some() {
                continue;
            }
        }
        let card = json!({"payload": {"aboutTask": {"taskId": task_id}}});
        due.push((id, session_id, args, created_at, card));
    }
    let mut cards: Vec<Value> = due.iter().map(|d| d.4.clone()).collect();
    super::card_priority::attach(db, &mut cards, today)?;
    let mut ranked: Vec<_> = due.into_iter().zip(cards).map(|(d, c)| (rank(&c["priority"]), d)).collect();
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then(a.1 .3.cmp(&b.1 .3)));
    let mut released = Vec::new();
    for (_, (id, session_id, args, _, _)) in ranked {
        let taken = db.execute("UPDATE assistant_card_queue SET released_at=?1 WHERE id=?2 AND released_at IS NULL", params![now, id])?;
        if taken == 1 {
            let args = serde_json::from_str(&args).unwrap_or(Value::Null);
            released.push(Released { id, session_id, args });
        }
    }
    Ok(released)
}

/// Notes what filing a released report gave: the card's id, or why it was not filed.
pub fn record_outcome(db: &Connection, id: &str, card_id: Option<&str>, outcome: &str) -> rusqlite::Result<()> {
    db.execute("UPDATE assistant_card_queue SET released_card=?2, outcome=?3 WHERE id=?1", params![id, card_id, outcome])?;
    Ok(())
}

/// Lets through whatever may go now and files it, one after another, so a series never gets two cards at once.
async fn release(s: &Server) {
    let now = jiff::Timestamp::now().as_millisecond();
    let today = jiff::Zoned::now().date().to_string();
    let claimed = api::db(s.clone(), move |db| {
        let on = enabled(&super::report_tools::assistant_settings(db));
        Ok(claim_due(db, on, now, &today)?)
    })
    .await;
    let claimed = match claimed {
        Ok(c) => c,
        Err(e) => {
            log_warn!("assistant-cards", "could not read the held decision cards: {}", e.1);
            return;
        }
    };
    for item in claimed {
        let filed = super::report_tools::file_queued(s.clone(), item.session_id.clone(), item.args.clone()).await;
        let (card_id, outcome) = match &filed {
            Ok(v) if v["isError"] != true => {
                let text = crate::mcp_http::outcome_line(v);
                let card = text_card_id(v);
                (card, if text.is_empty() { "filed".to_owned() } else { text })
            }
            Ok(v) => (None, format!("refused: {}", crate::mcp_http::outcome_line(v))),
            Err(e) => (None, format!("failed: {}", e.1)),
        };
        if card_id.is_none() {
            log_warn!("assistant-cards", "a held decision card was not filed when its turn came: {outcome}");
        }
        let id = item.id.clone();
        let _ = api::db(s.clone(), move |db| Ok(record_outcome(db, &id, card_id.as_deref(), &outcome)?)).await;
    }
}

/// The card id in a report tool answer (`{"cardId": …}` inside its text).
fn text_card_id(answer: &Value) -> Option<String> {
    answer["content"].as_array()?.iter().filter_map(|c| c["text"].as_str()).find_map(|t| {
        serde_json::from_str::<Value>(t).ok().and_then(|v| v["cardId"].as_str().map(str::to_owned))
    })
}

/// Starts watching card changes (and a slow tick for changes nobody announced); the handle stops it.
pub(crate) fn start(s: Server) -> tokio::task::JoinHandle<()> {
    let mut changes = super::card_store::changes().subscribe();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                change = changes.recv() => match change {
                    // Only a decision card leaving Waiting on you can free a series.
                    Ok(c) if c.card["status"] == "open" && c.change != "changed" => continue,
                    Ok(_) | Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => return,
                },
                _ = tick.tick() => {}
            }
            release(&s).await;
        }
    })
}

#[cfg(test)]
#[path = "card_queue_tests.rs"]
mod tests;
