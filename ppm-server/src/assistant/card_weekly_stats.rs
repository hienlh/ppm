//! Weekly "card clarity" figures: how often the user has to ask again about a decision card, how fast cards are
//! decided, and how many go unanswered. Without a number measured the same way every week, a change to how managers
//! write cards cannot be told apart from a good or a bad week.
//!
//! Once per ISO week (Monday morning in the Assistant's time zone, or the first tick after it when PPM was off) PPM reads
//! its own card store for the last seven days, has Claude Haiku label the typed replies in one batched pass, and keeps
//! the result in the settings row `card_weekly_stats`. Monday's digest card carries it as one line. Off unless the user
//! turns on `assistant.card_weekly_stats`. A week Haiku could not label is read by plain phrase matching and marked
//! `estimated`, so it is never mistaken for a measured one.
use crate::Server;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

#[path = "card_weekly_stats_labels.rs"]
mod labels;
use labels::{label_replies, Label};

const ROW: &str = "card_weekly_stats";
const HISTORY_MAX: usize = 26;
const DAY_MS: i64 = 86_400_000;
const FAST_MS: i64 = 15 * 60_000;
/// Fewer answered cards than this and one re-ask would name a project the worst.
const WORST_MIN_ANSWERED: u64 = 5;
const SECTION: &str = "Decision cards";
/// The account engine is up by then: a week labelled before it is would be stored as estimated for good.
const FIRST_TICK: std::time::Duration = std::time::Duration::from_secs(90);
const TICK: std::time::Duration = std::time::Duration::from_secs(15 * 60);

#[derive(Debug)]
struct Card {
    id: String,
    project: String,
    status: String,
    created_at: i64,
    task: Option<String>,
    /// The user answered it with the card's own controls.
    answered_by_user: bool,
    /// When a button (a choice or the OK) was pressed.
    pressed_at: Option<i64>,
    withdrawn: bool,
    superseded: bool,
    by_user: bool,
}

#[derive(Debug)]
struct Reply {
    card: usize,
    title: String,
    text: String,
    at: i64,
}

#[derive(Debug, Default)]
struct Sample {
    cards: Vec<Card>,
    replies: Vec<Reply>,
}

fn load(db: &Connection, now: i64) -> rusqlite::Result<Sample> {
    let since = now - 7 * DAY_MS;
    let mut sample = Sample::default();
    let mut index = HashMap::new();
    let mut titles = Vec::new();
    let mut superseded = HashSet::new();
    let mut stmt = db.prepare(&crate::chat::remembered_approvals::key_join(
        "SELECT c.id,p.name AS project_name,c.title,c.status,c.created_at,c.answer_json,c.payload_json
         FROM assistant_cards c LEFT JOIN projects p ON p.path=c.project_key
         WHERE c.kind='needs_decision' AND c.created_at>=?1 AND c.created_at<=?2 ORDER BY c.created_at,c.rowid",
    ))?;
    let mut rows = stmt.query(params![since, now])?;
    while let Some(r) = rows.next()? {
        let json_at = |i: usize| -> rusqlite::Result<Value> {
            Ok(r.get::<_, Option<String>>(i)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null))
        };
        let (answer, payload) = (json_at(5)?, json_at(6)?);
        let id: String = r.get(0)?;
        let status: String = r.get(3)?;
        let by_user = answer["by"] == "user";
        let answered_by_user = by_user && matches!(status.as_str(), "answered" | "resolved");
        let pressed = answered_by_user && (answer["choice"].is_object() || answer["ok"] == true);
        let task = match &payload["aboutTask"]["taskId"] {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            other => Some(other.to_string()),
        };
        superseded.extend(payload["supersedes"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned));
        let project = r
            .get::<_, Option<String>>(1)?
            .or_else(|| payload["projectName"].as_str().map(str::to_owned))
            .unwrap_or_else(|| "unknown".into());
        index.insert(id.clone(), sample.cards.len());
        titles.push(r.get::<_, String>(2)?);
        sample.cards.push(Card {
            id,
            project,
            status,
            created_at: r.get(4)?,
            task,
            answered_by_user,
            pressed_at: if pressed { answer["at"].as_i64() } else { None },
            withdrawn: answer["withdrawn"].is_object(),
            superseded: false,
            by_user,
        });
    }
    for card in &mut sample.cards {
        card.superseded = superseded.contains(&card.id);
    }
    let mut stmt = db.prepare("SELECT card_id,reply,created_at FROM assistant_card_replies WHERE created_at>=?1 ORDER BY created_at,rowid")?;
    let mut rows = stmt.query([since])?;
    while let Some(r) = rows.next()? {
        let Some(&card) = index.get(&r.get::<_, String>(0)?) else { continue };
        let text: String = r.get(1)?;
        if text.trim().is_empty() {
            continue;
        }
        sample.replies.push(Reply { card, title: titles[card].clone(), text, at: r.get(2)? });
    }
    Ok(sample)
}

// ── The figures ──────────────────────────────────────────────────────────────

#[derive(Default)]
struct Tally {
    cards: u64,
    answered: u64,
    reasked: u64,
    fast: u64,
    unanswered: u64,
    explains: u64,
    tasks: HashMap<String, u64>,
}

/// What one card adds to a tally.
#[derive(Clone, Default)]
struct Facts {
    replied: bool,
    reasked: bool,
    decided_fast: bool,
    explains: u64,
}

impl Tally {
    fn add(&mut self, card: &Card, facts: &Facts, now: i64) {
        self.cards += 1;
        if let Some(task) = &card.task {
            *self.tasks.entry(task.clone()).or_default() += 1;
        }
        if card.answered_by_user || facts.replied {
            self.answered += 1;
            self.reasked += u64::from(facts.reasked);
            self.fast += u64::from(facts.decided_fast);
            self.explains += facts.explains;
            return;
        }
        // A card the user dismissed themselves was seen and decided against; the rest nobody acted on.
        let dropped = card.status == "gone"
            || card.superseded
            || card.withdrawn
            || (matches!(card.status.as_str(), "dismissed" | "resolved") && !card.by_user)
            || (card.status == "open" && now - card.created_at > DAY_MS);
        self.unanswered += u64::from(dropped);
    }

    fn json(&self) -> Value {
        let rate = |part: u64, whole: u64| {
            if whole == 0 {
                Value::Null
            } else {
                json!((part as f64 * 1000.0 / whole as f64).round() / 10.0)
            }
        };
        let chained = self.tasks.values().filter(|n| **n >= 3).count() as u64;
        json!({
            "cards": self.cards,
            "answered": self.answered,
            "reasksPer100": rate(self.reasked, self.answered),
            "fastPct": rate(self.fast, self.answered),
            "tasks3Pct": rate(chained, self.tasks.len() as u64),
            "unansweredPct": rate(self.unanswered, self.cards),
            "explainPer100": rate(self.explains, self.answered),
        })
    }
}

/// One week's entry, overall and per project. `labels` is aligned with `sample.replies`.
fn measure(week: &str, sample: &Sample, labels: &[Label], estimated: bool, now: i64) -> Value {
    let mut facts = vec![Facts::default(); sample.cards.len()];
    for (reply, label) in sample.replies.iter().zip(labels) {
        let f = &mut facts[reply.card];
        f.replied = true;
        f.reasked |= label.is_reask();
        f.explains += u64::from(*label == Label::Explain);
        f.decided_fast |= *label == Label::Decide && reply.at - sample.cards[reply.card].created_at <= FAST_MS;
    }
    let mut overall = Tally::default();
    let mut projects: BTreeMap<&str, Tally> = BTreeMap::new();
    for (card, mut f) in sample.cards.iter().zip(facts) {
        f.decided_fast |= card.pressed_at.is_some_and(|at| at - card.created_at <= FAST_MS);
        overall.add(card, &f, now);
        projects.entry(card.project.as_str()).or_default().add(card, &f, now);
    }
    let projects: Map<String, Value> = projects.iter().map(|(name, t)| ((*name).to_owned(), t.json())).collect();
    json!({"week": week, "estimated": estimated, "overall": overall.json(), "projects": projects})
}

// ── Stored weeks and when the next one is due ────────────────────────────────

fn state(db: &Connection) -> rusqlite::Result<Value> {
    let text: Option<String> = db.query_row("SELECT value FROM settings WHERE key=?1", [ROW], |r| r.get(0)).optional()?;
    Ok(text.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null))
}

fn save(db: &Connection, entry: Value) -> rusqlite::Result<()> {
    let week = entry["week"].clone();
    let mut history = state(db)?["history"].as_array().cloned().unwrap_or_default();
    history.retain(|e| e["week"] != week);
    history.push(entry);
    let extra = history.len().saturating_sub(HISTORY_MAX);
    history.drain(..extra);
    db.execute(
        "INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![ROW, json!({"lastWeek": week, "history": history}).to_string()],
    )?;
    Ok(())
}

/// The last measured week's figures.
#[allow(dead_code)]
pub(crate) fn latest(db: &Connection) -> Option<Value> {
    state(db).ok()?["history"].as_array()?.last().cloned()
}

fn enabled(settings: &Value) -> bool {
    settings["card_weekly_stats"].as_bool().unwrap_or(false)
}

/// The ISO week of a "YYYY-MM-DD" date, and whether that date is its Monday.
fn week_of(date: &str) -> Option<(String, bool)> {
    let day: jiff::civil::Date = date.parse().ok()?;
    let iso = day.iso_week_date();
    Some((format!("{}-W{:02}", iso.year(), iso.week()), day.weekday() == jiff::civil::Weekday::Monday))
}

/// 05:00, or an hour before an earlier digest, so the line is ready when Monday's card is put together.
fn monday_run_time(settings: &Value) -> String {
    let digest = settings["digest"]["time"]
        .as_str()
        .and_then(|t| t.split_once(':'))
        .and_then(|(h, m)| Some(h.parse::<i64>().ok()? * 60 + m.parse::<i64>().ok()?))
        .unwrap_or(8 * 60);
    let at = (digest - 60).clamp(0, 5 * 60);
    format!("{:02}:{:02}", at / 60, at % 60)
}

/// The week to measure now, if one is owed. A PPM that was off on Monday measures on its next tick that week.
fn due_week(db: &Connection, now: i64) -> rusqlite::Result<Option<String>> {
    let settings = super::report_tools::assistant_settings(db);
    if !enabled(&settings) {
        return Ok(None);
    }
    let zone = super::digest::digest_zone(settings["timezone"].as_str());
    let today = super::digest::local_date(now, &zone);
    let Some((week, monday)) = week_of(&today) else { return Ok(None) };
    if state(db)?["lastWeek"] == week.as_str() {
        return Ok(None);
    }
    if monday && now < super::digest::instant_of(&today, &monday_run_time(&settings), &zone) {
        return Ok(None);
    }
    Ok(Some(week))
}

fn prepare(db: &Connection, now: i64) -> rusqlite::Result<Option<(String, Sample)>> {
    let Some(week) = due_week(db, now)? else { return Ok(None) };
    Ok(Some((week, load(db, now)?)))
}

// ── The weekly job ───────────────────────────────────────────────────────────

/// Database work off the async threads, on the server's own database.
async fn with_db<T: Send + 'static>(s: &Server, f: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static) -> Result<T, String> {
    let (home, id) = (s.home.clone(), s.db_id);
    tokio::task::spawn_blocking(move || {
        let db = crate::storage::open_known(&home, Some(id)).map_err(|e| e.to_string())?;
        f(&*db).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

async fn tick(s: &Server, now: i64) -> Result<(), String> {
    let Some((week, sample)) = with_db(s, move |db| prepare(db, now)).await? else { return Ok(()) };
    let (labels, estimated) = label_replies(s, &sample.replies).await;
    let entry = measure(&week, &sample, &labels, estimated, now);
    with_db(s, move |db| save(db, entry)).await?;
    log_info!("card-stats", "card figures for {week} saved ({} cards)", sample.cards.len());
    Ok(())
}

/// The job; it only reads a settings row on the ticks where nothing is due. A failed week is tried again next tick.
pub(crate) fn start(s: Server) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        tokio::time::sleep(FIRST_TICK).await;
        loop {
            if let Err(e) = tick(&s, jiff::Timestamp::now().as_millisecond()).await {
                log_warn!("card-stats", "could not measure the week's cards: {e}");
            }
            tokio::time::sleep(TICK).await;
        }
    })
}

// ── The digest line ──────────────────────────────────────────────────────────

/// The line for the digest of `date`: only on a Monday whose week has been measured.
fn digest_line(db: &Connection, date: &str) -> Option<String> {
    if !enabled(&super::report_tools::assistant_settings(db)) {
        return None;
    }
    let (week, monday) = week_of(date)?;
    let stored = state(db).ok()?;
    let history = stored["history"].as_array()?;
    let (last, earlier) = history.split_last()?;
    if !monday || last["week"] != week.as_str() {
        return None;
    }
    let whole = |v: &Value| v.as_f64().map(|n| n.round() as i64);
    let reasks = whole(&last["overall"]["reasksPer100"])?;
    let was = earlier
        .last()
        .and_then(|e| whole(&e["overall"]["reasksPer100"]))
        .map_or_else(String::new, |n| format!(" (was {n})"));
    let mut line = format!("Cards last week: re-asks {reasks}/100{was}");
    if let Some(fast) = whole(&last["overall"]["fastPct"]) {
        line.push_str(&format!(", decided within 15 min {fast}%"));
    }
    let worst = last["projects"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, p)| p["answered"].as_u64().is_some_and(|n| n >= WORST_MIN_ANSWERED))
        .filter_map(|(name, p)| Some((name, whole(&p["reasksPer100"])?)))
        .max_by_key(|(_, n)| *n);
    if let Some((name, n)) = worst.filter(|(_, n)| *n > 0) {
        line.push_str(&format!(", worst project: {name} {n}"));
    }
    if last["estimated"] == true {
        line.push_str(" (estimated)");
    }
    line.push('.');
    Some(line)
}

/// Adds the line to a digest card about to be stored, as a section of its own: every surface that draws the digest
/// already draws sections. The card's title, counted before this, still names the managers' projects and items only.
pub(crate) fn add_to_digest(db: &Connection, card: &mut Value) {
    let Some(line) = digest_line(db, card["payload"]["date"].as_str().unwrap_or("")) else { return };
    if let Some(sections) = card["payload"]["projects"].as_array_mut() {
        sections.push(json!({"name": SECTION, "state": "answered", "items": [line]}));
    }
}

#[cfg(test)]
#[path = "card_weekly_stats_tests.rs"]
mod tests;
