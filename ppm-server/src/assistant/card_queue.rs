//! One decision card of a series in front of the user at a time.
//!
//! Managers often send several cards about one matter at once ("mục 1/8" … "mục 8/8", or five cards about one task in
//! three minutes). The user answers them one by one anyway, and a card read while seven others of the same matter wait
//! is harder to answer than one read alone. So a `needs_decision` card whose series already has a card waiting — the
//! same task (`aboutTask`), or the same numbered run in its title — is held here instead of filed. It is held inside the
//! filing transaction, after every check filing makes (so a held card is one PPM already accepted), and the decision and
//! the hold are one step, so two cards of a series sent at once cannot both get through.
//!
//! When that card leaves Waiting on you (answered, pressed, withdrawn, replaced, expired), the next card of the series is
//! filed at once through the ordinary report path (`report_tools::file_queued`): the user's answer goes to the manager
//! straight away as always, and the next card does not wait for the manager to finish acting on it. A row is marked
//! filed in the same transaction that files its card, so a restart between the two never loses or doubles it.
//!
//! When several series free up at once, the card of the most pressing task goes first (task urgency, then importance,
//! then age); within one series cards keep the order the manager sent them. Urgent cards, cards that replace an earlier
//! one (`supersedes`), cards with files or images and reports with a hand-off (`needs`) are never held. A card of a series
//! with a card waiting skips the duplicate guard's "what is this to the waiting card?" question and goes straight into
//! line, unless its title is nearly the same as a waiting one: that is the same question asked again, and the guard asks.
//!
//! A card is never held for long, nor behind a card the user put aside: a snoozed card, or one the user asked a question
//! on (`askOnCard`), does not hold its series, and a held card goes to the user after `HOLD_MAX_MS` (6 hours) whatever
//! waits ahead of it. The open card says how many cards of its matter wait behind it (`heldBehind`).
//!
//! Nothing happens to a held card unseen. A manager drops one with `report_withdraw` and its `q-…` id. PPM tells the
//! manager chat when a held card went to the user because it had waited 6 hours, when its turn came but filing refused
//! it, and when it was dropped because its task closed. Off by default: one card at a time is how one user asked to see
//! cards, not every user's; on when the user turns on Settings → PPM Assistant → "Show me one card of a matter at a
//! time" (`assistant.card_queue`). Turning it off files everything held.
use super::card_lint::series_match;
use crate::{api, Server};
use rusqlite::{params, Connection};
use serde_json::{json, Map, Value};
use std::{collections::HashSet, time::Duration};
use tokio::sync::broadcast::error::RecvError;

/// The settings key, under the Assistant's settings.
pub const SETTING: &str = "card_queue";
/// The longest a card is held: after this it goes to the user whatever waits ahead of it, and its manager is told.
pub const HOLD_MAX_MS: i64 = 6 * 60 * 60_000;
/// Titles this alike (word share), in one series, are the same question asked again.
pub const NEAR_DUPLICATE: f64 = 0.6;
/// How often the queue is looked at even without a card change (a card that expired without an announcement).
const TICK: Duration = Duration::from_secs(30);
/// A held card's id starts with this, so `report_withdraw` can tell it from a card id.
pub const ID_PREFIX: &str = "q-";

/// Whether the user turned the queue on (off by default).
pub fn enabled(assistant_settings: &Value) -> bool {
    assistant_settings[SETTING].as_bool().unwrap_or(false)
}

/// The series a card belongs to: its task when it names one, else its numbered run (per manager chat), keyed by the
/// part of the title before the counter and the run's length. `None`: the card stands alone.
pub fn series_key(project_key: &str, session_id: &str, title: &str, task_id: Option<&str>) -> Option<String> {
    if let Some(task) = task_id.filter(|t| !t.is_empty()) {
        return Some(format!("task\n{project_key}\n{task}"));
    }
    let (at, _, total) = series_match(title)?;
    let stem = title[..at].trim_end_matches(|c: char| c.is_whitespace() || "([·:-–—".contains(c) || c.is_alphabetic() && c.eq_ignore_ascii_case(&'q'));
    let stem = stem.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ");
    Some(format!("series\n{session_id}\n{stem}\n{total}"))
}

/// The open decision card of this series that holds the rest back, as (id, title). A snoozed card, or one the user asked
/// a question on (`askOnCard`), is open but put aside: it holds nothing.
fn open_in_series(db: &Connection, project_key: &str, key: &str) -> rusqlite::Result<Option<(String, String)>> {
    let mut stmt = db.prepare(
        "SELECT id, session_id, title, json_extract(payload_json,'$.aboutTask.taskId') FROM assistant_cards
         WHERE status='open' AND kind='needs_decision' AND project_key=?1 AND snoozed_until IS NULL
           AND json_extract(payload_json,'$.askOnCard') IS NOT 1
         ORDER BY created_at",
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

/// Rows of a series still to come: held, or let through and not yet filed (in flight).
const WAITING_ROWS: &str = "released_at IS NULL OR outcome IS NULL";

fn waiting_in_series(db: &Connection, key: &str) -> rusqlite::Result<i64> {
    db.query_row(&format!("SELECT count(*) FROM assistant_card_queue WHERE series=?1 AND ({WAITING_ROWS})"), params![key], |r| r.get(0))
}

/// What becomes of a report: filed now, or held behind the series' waiting card.
#[derive(Debug, PartialEq)]
pub enum Decision {
    File,
    /// Held: `position` in line (1 = next), behind the card titled `behind`.
    Hold { key: String, position: i64, behind: String },
}

/// Whether this report is held. `task_id` is the task filing resolved its `task` to.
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
    let waiting = waiting_in_series(db, &key)?;
    let open = open_in_series(db, project_key, &key)?;
    if open.is_none() && waiting == 0 {
        return Ok(Decision::File);
    }
    let behind = match open {
        Some((_, title)) => title,
        None => db.query_row(
            &format!("SELECT title FROM assistant_card_queue WHERE series=?1 AND ({WAITING_ROWS}) ORDER BY created_at DESC, rowid DESC LIMIT 1"),
            params![key],
            |r| r.get(0),
        )?,
    };
    // Its place among the held cards; a card in flight shows before them all.
    let held_before: i64 = db.query_row("SELECT count(*) FROM assistant_card_queue WHERE series=?1 AND released_at IS NULL", params![key], |r| r.get(0))?;
    Ok(Decision::Hold { key, position: held_before + 1, behind })
}

/// Holds a checked report; returns the row's id.
pub fn enqueue(db: &Connection, key: &str, project_key: &str, session_id: &str, task_id: Option<&str>, args: &Map<String, Value>, now: i64) -> rusqlite::Result<String> {
    let id = format!("{ID_PREFIX}{}", uuid::Uuid::new_v4());
    let title = args.get("title").and_then(Value::as_str).unwrap_or("");
    // Kept as the manager sent it: what filing added (the user's words) is looked up afresh when the card goes, and a
    // field the manager may not send would get the card refused then.
    let mut args = args.clone();
    args.remove(super::card_user_said::PAYLOAD_KEY);
    db.execute(
        "INSERT INTO assistant_card_queue(id,project_key,session_id,series,task_id,title,args_json,created_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![id, project_key, session_id, key, task_id, title, Value::Object(args).to_string(), now],
    )?;
    Ok(id)
}

/// Called by filing, inside its transaction, once the report passed every check: holds it when its series already has a
/// card waiting, returning the manager's answer; `None` files it now.
pub fn hold_in_tx(
    db: &Connection,
    assistant_settings: &Value,
    project_key: &str,
    session_id: &str,
    args: &Map<String, Value>,
    task_id: Option<&str>,
    now: i64,
) -> rusqlite::Result<Option<String>> {
    Ok(match decide(db, assistant_settings, project_key, session_id, args, task_id)? {
        Decision::File => None,
        Decision::Hold { key, position, behind } => {
            let id = enqueue(db, &key, project_key, session_id, task_id, args, now)?;
            Some(held_answer(&id, position, &behind))
        }
    })
}

/// Whether a report skips the duplicate guard's question about its series: it will be held behind a card of its series,
/// and its title is not nearly the same as the waiting card's or a held one's.
pub fn skips_duplicate_guard(
    db: &Connection,
    assistant_settings: &Value,
    project_key: &str,
    session_id: &str,
    args: &Map<String, Value>,
    task_id: Option<&str>,
) -> rusqlite::Result<bool> {
    let Decision::Hold { key, .. } = decide(db, assistant_settings, project_key, session_id, args, task_id)? else { return Ok(false) };
    let title = args.get("title").and_then(Value::as_str).unwrap_or("");
    let mut stmt = db.prepare(&format!("SELECT title FROM assistant_card_queue WHERE series=?1 AND ({WAITING_ROWS})"))?;
    let mut titles = stmt.query_map(params![key], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    if let Some((_, open)) = open_in_series(db, project_key, &key)? {
        titles.push(open);
    }
    Ok(!titles.iter().any(|t| super::report_duplicates::title_likeness(title, t) >= NEAR_DUPLICATE))
}

/// The open card of the series a report joins the line behind, for the duplicate guard to leave out (it still compares
/// the report with every other open card); `None` when the report does not skip it. Called by filing, inside its
/// transaction, before the guard. A series with no open card (only held ones) has nothing to leave out.
pub fn series_card_to_skip(
    db: &Connection,
    assistant_settings: &Value,
    project_key: &str,
    session_id: &str,
    args: &Map<String, Value>,
    task_id: Option<&str>,
) -> rusqlite::Result<Option<String>> {
    if !skips_duplicate_guard(db, assistant_settings, project_key, session_id, args, task_id)? {
        return Ok(None);
    }
    let title = args.get("title").and_then(Value::as_str).unwrap_or("");
    let Some(key) = series_key(project_key, session_id, title, task_id) else { return Ok(None) };
    Ok(open_in_series(db, project_key, &key)?.map(|(id, _)| id))
}

/// Called by filing, inside the transaction that files a released report's card.
pub fn mark_filed(db: &Connection, queue_id: &str, card_id: &str) -> rusqlite::Result<()> {
    record_outcome(db, queue_id, Some(card_id), "filed")
}

/// What the manager is told about a held card.
pub fn held_answer(id: &str, position: i64, behind: &str) -> String {
    let place = if position == 1 { "next in line".to_owned() } else { format!("number {position} in line") };
    json!({
        "queued": true,
        "queueId": id,
        "position": position,
        "note": format!(
            "Not shown yet: the user sees one card of a matter at a time. This card is {place} behind \"{behind}\" and goes to them by itself as soon as they answer that card or it leaves Waiting on you (withdrawn, replaced, expired). Their answer to each card reaches you the moment they give it: act on it at once, without waiting for the rest. If this card is no longer needed, drop it with `report_withdraw` and cards: [\"{id}\"]. It goes to the user after 6 hours at the latest, and PPM tells you if it went that way."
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
    /// Let through because it had waited `HOLD_MAX_MS`, not because the card ahead left.
    pub overdue: bool,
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

/// After a restart: rows let through whose card was never filed (filing marks its row in the same transaction) wait
/// again, so none is lost.
pub fn recover(db: &Connection) -> rusqlite::Result<usize> {
    db.execute("UPDATE assistant_card_queue SET released_at=NULL WHERE released_at IS NOT NULL AND outcome IS NULL", [])
}

/// Takes every held report that may go now: the oldest of each series whose open card is gone, or that has waited
/// `HOLD_MAX_MS`, and that has nothing in flight (or every held report when the queue is off), most pressing first. Each is marked let through here, so a
/// report is never let through twice. `today` is the local date (`YYYY-MM-DD`) the task urgency is read for.
pub fn claim_due(db: &Connection, queue_on: bool, now: i64, today: &str) -> rusqlite::Result<Vec<Released>> {
    // A series with a card in flight waits for it to be filed.
    let mut seen: HashSet<String> = {
        let mut stmt = db.prepare("SELECT DISTINCT series FROM assistant_card_queue WHERE released_at IS NOT NULL AND outcome IS NULL")?;
        let busy = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<HashSet<_>>>()?;
        if queue_on { busy } else { HashSet::new() }
    };
    let mut stmt = db.prepare(
        "SELECT id, project_key, session_id, series, task_id, args_json, created_at FROM assistant_card_queue
         WHERE released_at IS NULL ORDER BY created_at, rowid",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, String>(5)?, r.get::<_, i64>(6)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut due = Vec::new();
    for (id, project_key, session_id, series, task_id, args, created_at) in rows {
        let mut overdue = false;
        if queue_on {
            // Only the oldest of a series may go: once its open card is gone, or once it has waited long enough.
            if !seen.insert(series.clone()) {
                continue;
            }
            overdue = now - created_at >= HOLD_MAX_MS;
            if !overdue && open_in_series(db, &project_key, &series)?.is_some() {
                continue;
            }
            overdue = overdue && open_in_series(db, &project_key, &series)?.is_some();
        }
        let card = json!({"payload": {"aboutTask": {"taskId": task_id}}});
        due.push((id, session_id, args, created_at, card, overdue));
    }
    let mut cards: Vec<Value> = due.iter().map(|d| d.4.clone()).collect();
    super::card_priority::attach(db, &mut cards, today)?;
    let mut ranked: Vec<_> = due.into_iter().zip(cards).map(|(d, c)| (rank(&c["priority"]), d)).collect();
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then(a.1 .3.cmp(&b.1 .3)));
    let mut released = Vec::new();
    for (_, (id, session_id, args, _, _, overdue)) in ranked {
        let taken = db.execute("UPDATE assistant_card_queue SET released_at=?1 WHERE id=?2 AND released_at IS NULL", params![now, id])?;
        if taken == 1 {
            let args = serde_json::from_str(&args).unwrap_or(Value::Null);
            released.push(Released { id, session_id, args, overdue });
        }
    }
    Ok(released)
}

/// A short message PPM puts in a manager chat about one of its held cards.
#[derive(Debug, Clone, PartialEq)]
pub struct Notice {
    pub session_id: String,
    pub text: String,
}

/// Held cards whose task closed: dropped, each with a word to its manager.
pub fn drop_closed(db: &Connection, now: i64) -> rusqlite::Result<Vec<Notice>> {
    let mut stmt = db.prepare(
        "SELECT q.id, q.session_id, q.title FROM assistant_card_queue q JOIN tasks t ON t.id=q.task_id
         WHERE q.released_at IS NULL AND (t.closed_at IS NOT NULL OR t.deleted_at IS NOT NULL)",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    let mut notices = Vec::new();
    for (id, session_id, title) in rows {
        if db.execute("UPDATE assistant_card_queue SET released_at=?2, outcome='dropped: task closed' WHERE id=?1 AND released_at IS NULL", params![id, now])? == 1 {
            notices.push(Notice { session_id, text: format!("PPM: your held decision card \"{title}\" ({id}) was dropped before the user saw it, because its task was closed. File it again if it still matters.") });
        }
    }
    Ok(notices)
}

/// What a manager is told when its held card went to the user because it had waited `HOLD_MAX_MS`.
pub fn overdue_notice(session_id: &str, id: &str, title: &str) -> Notice {
    Notice {
        session_id: session_id.to_owned(),
        text: format!("PPM: your decision card \"{title}\" ({id}) had waited 6 hours behind another card of the same matter, so PPM showed it to the user now rather than hold it longer. If it is out of date, withdraw it."),
    }
}

/// How many held cards wait behind each open decision card of `cards` (rendered cards, as the waiting list serves them),
/// set as `heldBehind` when there are any, so the user knows more of the matter is coming.
pub fn attach_held_counts(db: &Connection, cards: &mut [Value]) -> rusqlite::Result<()> {
    let held: i64 = db.query_row("SELECT count(*) FROM assistant_card_queue WHERE released_at IS NULL", [], |r| r.get(0))?;
    if held == 0 {
        return Ok(());
    }
    for card in cards.iter_mut() {
        if card["kind"] != "needs_decision" || card["status"] != "open" {
            continue;
        }
        let (Some(project), Some(title)) = (card["projectKey"].as_str(), card["title"].as_str()) else { continue };
        let Some(key) = series_key(project, card["sessionId"].as_str().unwrap_or(""), title, card["payload"]["aboutTask"]["taskId"].as_str()) else { continue };
        let n: i64 = db.query_row("SELECT count(*) FROM assistant_card_queue WHERE series=?1 AND released_at IS NULL", params![key], |r| r.get(0))?;
        if n > 0 {
            card["heldBehind"] = json!(n);
        }
    }
    Ok(())
}

/// What a manager is told when a held card's turn came and filing refused it.
pub fn refused_notice(session_id: &str, id: &str, title: &str, why: &str) -> Notice {
    Notice {
        session_id: session_id.to_owned(),
        text: format!("PPM: your held decision card \"{title}\" ({id}) could not be filed when its turn came, so the user has not seen it: {}. File it again, fixed, if it still matters.", why.trim_end_matches('.')),
    }
}

/// Notes what became of a row: the card filed for it, or why there is none.
pub fn record_outcome(db: &Connection, id: &str, card_id: Option<&str>, outcome: &str) -> rusqlite::Result<()> {
    db.execute("UPDATE assistant_card_queue SET released_card=?2, outcome=?3 WHERE id=?1", params![id, card_id, outcome])?;
    Ok(())
}

/// Marks a let-through row whose filing named a card without marking the row (an existing card answered for it).
pub fn settle_unmarked(db: &Connection, id: &str, card_id: Option<&str>) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE assistant_card_queue SET released_card=?2, outcome='answered by an existing card' WHERE id=?1 AND outcome IS NULL",
        params![id, card_id],
    )?;
    Ok(())
}

/// The refs `report_withdraw`'s `cards` names: a list, a JSON list written as text, or one string of ids separated by
/// commas, semicolons or spaces (quotes stripped), as `report_tools::card_ref_list` reads it.
fn card_refs(cards: &Value) -> Vec<String> {
    let words = |text: &str| -> Vec<String> {
        let text = text.trim();
        if text.starts_with('[') {
            if let Ok(Value::Array(all)) = serde_json::from_str::<Value>(text) {
                return all.iter().filter_map(Value::as_str).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect();
            }
        }
        text.trim_start_matches('[')
            .trim_end_matches(']')
            .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
            .map(|t| t.trim_matches(['"', '\'', '`']))
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .collect()
    };
    match cards {
        Value::Array(all) => all.iter().filter_map(Value::as_str).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect(),
        Value::String(one) => words(one),
        _ => Vec::new(),
    }
}

/// A word that names a card: its id or an 8+ character prefix of it.
fn looks_like_card(word: &str) -> bool {
    word.len() >= 8 && word.chars().next().is_some_and(|c| c.is_ascii_hexdigit()) && word.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// What `report_withdraw` does with held cards (`q-…` ids): drops the ones this manager chat holds, and leaves the
/// rest of the call to the ordinary withdrawal. Returns the call left over (`None` when it named only held cards) and
/// a line for the manager's answer, which is an error when the call named only held cards and none could be dropped.
pub fn withdraw_held(db: &Connection, session_id: &str, args: &Map<String, Value>, now: i64) -> rusqlite::Result<(Option<Map<String, Value>>, Option<String>, bool)> {
    let Some(cards) = args.get("cards") else { return Ok((Some(args.clone()), None, false)) };
    let refs = card_refs(cards);
    let (held, rest): (Vec<String>, Vec<String>) = refs.into_iter().partition(|r| r.starts_with(ID_PREFIX));
    if held.is_empty() {
        return Ok((Some(args.clone()), None, false));
    }
    // Words around the ids ("q-… and 916285e9, both moot") are prose, not more cards.
    let ids: Vec<String> = rest.iter().filter(|w| looks_like_card(w)).cloned().collect();
    let rest = if ids.is_empty() { rest } else { ids };
    let mut dropped = 0;
    for id in &held {
        dropped += db.execute(
            "UPDATE assistant_card_queue SET released_at=?3, outcome='withdrawn by the manager' WHERE id=?1 AND session_id=?2 AND released_at IS NULL",
            params![id, session_id, now],
        )?;
    }
    let note = format!(
        "{dropped} of the {} held card(s) named were dropped before the user saw them{}.",
        held.len(),
        if dropped < held.len() { "; the others were already shown, dropped, or are not yours" } else { "" }
    );
    if rest.is_empty() {
        return Ok((None, Some(note), dropped == 0));
    }
    let mut left = args.clone();
    left.insert("cards".into(), json!(rest));
    Ok((Some(left), Some(note), false))
}

/// Lets through whatever may go now and files it, one after another, so a series never gets two cards at once.
async fn release(s: &Server) {
    let now = jiff::Timestamp::now().as_millisecond();
    // Notices are read after the claim (a card let through now is not "still waiting") and apart from it, so a notice
    // that cannot be read never stops the queue.
    let claimed = api::db(s.clone(), move |db| {
        let on = enabled(&super::report_tools::assistant_settings(db));
        // A task's due date is read in the user's own zone, as the task list and the digest read it.
        let today = jiff::tz::TimeZone::get(&super::card_snooze_service::user_zone(db))
            .map(|tz| jiff::Timestamp::now().to_zoned(tz).date().to_string())
            .unwrap_or_else(|_| jiff::Zoned::now().date().to_string());
        Ok(claim_due(db, on, now, &today)?)
    })
    .await;
    match api::db(s.clone(), move |db| Ok(drop_closed(db, now)?))
    .await
    {
        Ok(notices) => notices.into_iter().for_each(|n| spawn_tell(s, n)),
        Err(e) => log_warn!("assistant-cards", "could not read the held cards to tell managers about: {}", e.1),
    }
    let claimed = match claimed {
        Ok(claimed) => claimed,
        Err(e) => {
            log_warn!("assistant-cards", "could not read the held decision cards: {}", e.1);
            return;
        }
    };
    for item in claimed {
        let filed = super::report_tools::file_queued(s.clone(), item.session_id.clone(), item.args.clone(), item.id.clone()).await;
        // A filed card marked its row in the transaction that filed it. An answer naming a card that is not new (the
        // chat's own approval card stood in for it) leaves the row unmarked: mark it, or the series waits forever.
        let outcome = match &filed {
            Ok(v) if v["isError"] != true && text_card_id(v).is_some() => {
                let (id, card) = (item.id.clone(), text_card_id(v));
                let _ = api::db(s.clone(), move |db| Ok(settle_unmarked(db, &id, card.as_deref())?)).await;
                if item.overdue {
                    spawn_tell(s, overdue_notice(&item.session_id, &item.id, item.args["title"].as_str().unwrap_or("")));
                }
                continue;
            }
            Ok(v) if v["isError"] != true => format!("not filed: {}", crate::mcp_http::outcome_line(v)),
            Ok(v) => format!("refused: {}", crate::mcp_http::outcome_line(v)),
            Err(e) => format!("failed: {}", e.1),
        };
        log_warn!("assistant-cards", "a held decision card was not filed when its turn came: {outcome}");
        let title = item.args["title"].as_str().unwrap_or("").to_owned();
        let notice = refused_notice(&item.session_id, &item.id, &title, &outcome);
        // Recorded before the manager is told, so a restart in between never files and tells twice.
        let id = item.id.clone();
        let _ = api::db(s.clone(), move |db| Ok(record_outcome(db, &id, None, &outcome)?)).await;
        spawn_tell(s, notice);
    }
}

/// Tells a manager chat without holding up the queue: opening a chat can take a while.
fn spawn_tell(s: &Server, notice: Notice) {
    let s = s.clone();
    tokio::spawn(async move { tell_manager(&s, notice).await });
}

/// Puts a notice in its manager chat as a note from PPM, behind any turn running there.
async fn tell_manager(s: &Server, notice: Notice) {
    let session = notice.session_id.clone();
    let who = api::db(s.clone(), move |db| {
        use rusqlite::OptionalExtension;
        let sql = crate::chat::remembered_approvals::key_join(
            "SELECT m.provider_id, p.name FROM manager_chats m LEFT JOIN projects p ON p.path=m.project_key WHERE m.session_id=?1",
        );
        Ok(db.query_row(&sql, params![session], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))).optional()?)
    })
    .await;
    match who {
        Ok(Some((provider, Some(project)))) => {
            if let Err(e) = crate::chat::socket::deliver_system_note(s.clone(), project, notice.session_id, provider, notice.text).await {
                log_warn!("assistant-cards", "could not tell a manager chat about its held card: {}", e.1);
            }
        }
        _ => log_warn!("assistant-cards", "no manager chat to tell about a held card: {}", notice.text),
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
        match api::db(s.clone(), |db| Ok(recover(db)?)).await {
            Ok(n) if n > 0 => log_info!("assistant-cards", "{n} held decision card(s) cut off by the restart wait again"),
            Ok(_) => {}
            Err(e) => log_warn!("assistant-cards", "could not recover held decision cards: {}", e.1),
        }
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                change = changes.recv() => match change {
                    // A card that is still open frees nothing, unless it changed (an update can move it out of a series).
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
#[cfg(test)]
#[path = "card_queue_release_tests.rs"]
mod release_tests;
