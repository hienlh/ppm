//! The night controller (ppm/162 design §5): asks the manager for tonight's work, shows the evening card (or arms the
//! night by itself above *Off*), starts one chat per item in its own worktree, keeps them going while the budget
//! allows, and at the wake time stops them, commits what they left and writes the morning report and journal lines.
//!
//! One loop ticks every 30 seconds over every project with Overnight on. Each tick reads the state from the database
//! and does at most one step per night, so a restart of PPM resumes where the last tick stopped. The decision of what
//! to do is [`step`], a pure function; the rest carries it out.

use super::budget::{self, AccountUse, Allowance, BudgetSettings, RunCheck, Window};
use super::settings::{minutes, Autonomy, Settings};
use super::store::{self, Item, NewItem, Night};
use super::worktree::{self, Checkpoint};
use crate::{api, Server};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::Duration;

const TICK: Duration = Duration::from_secs(30);
/// Turns one item may take (the first plus nudges to continue) before the night gives up on it.
pub(crate) const MAX_RUNS: i64 = 8;
/// A nudge is not repeated sooner than this, whatever the chat's phase says (a turn may take a moment to start).
const NUDGE_GAP_MS: i64 = 90_000;
/// Usage is read again from the provider when the last reading is older than this.
const USAGE_FRESH_MS: i64 = 10 * 60_000;
pub(crate) const CARD_START: &str = "start";
pub(crate) const CARD_SKIP: &str = "skip";

/// The times of one night, in ms since the epoch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Times {
    pub plan: i64,
    pub card: i64,
    pub answer_by: i64,
    pub start: i64,
    pub wake: i64,
}

/// The night a moment belongs to: its evening's date (before noon, the day before).
pub(crate) fn night_key(now: &jiff::Zoned) -> String {
    let d = now.date();
    if now.hour() < 12 { d.yesterday().map(|d| d.to_string()).unwrap_or_else(|_| d.to_string()) } else { d.to_string() }
}

/// The settings' clock times placed on `night` (an evening's date) in `tz`: evening times on that date, morning times
/// on the next.
pub(crate) fn times(night: &str, s: &Settings, tz: &jiff::tz::TimeZone) -> Option<Times> {
    let date: jiff::civil::Date = night.parse().ok()?;
    let at = |hhmm: &str| -> Option<i64> {
        let m = minutes(hhmm)?;
        let day = if m >= 12 * 60 { date } else { date.tomorrow().ok()? };
        let t = day.at((m / 60) as i8, (m % 60) as i8, 0, 0);
        Some(t.to_zoned(tz.clone()).ok()?.timestamp().as_millisecond())
    };
    Some(Times { plan: at(&s.plan_at)?, card: at(&s.card_at)?, answer_by: at(&s.answer_by)?, start: at(&s.start_at)?, wake: at(&s.wake_at)? })
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Step {
    Nothing,
    /// Make tonight's night and ask the manager for its work.
    Plan,
    /// End the night before it ran, with the reason.
    Skip(&'static str),
    /// *Off*: the evening card asking the user to start.
    SendCard,
    /// *Manager decides* / *No limits*: armed without asking, with an FYI card.
    AutoArm,
    /// The evening card is out: read its answer; `expired` once the answer-by time passed.
    ReadCard { expired: bool },
    Start,
    Drive,
    Finish(&'static str),
}

/// What one tick does for one project's night. `level` is the night's effective autonomy (the lower of the settings'
/// and the night's own).
pub(crate) fn step(night: Option<&Night>, s: &Settings, t: &Times, now: i64) -> Step {
    let Some(n) = night else {
        return if s.enabled && now >= t.plan && now < t.start { Step::Plan } else { Step::Nothing };
    };
    let level = s.autonomy.min(n.autonomy);
    let state = n.state.as_str();
    if !s.enabled {
        return match state {
            "planning" | "proposed" | "awaiting" | "armed" => Step::Skip("Overnight was switched off for this project."),
            "running" => Step::Finish("Overnight was switched off for this project."),
            _ => Step::Nothing,
        };
    }
    match state {
        "planning" => {
            let deadline = if level == Autonomy::Off { t.answer_by } else { t.start };
            if now >= deadline { Step::Skip("The manager proposed no work for tonight.") } else { Step::Nothing }
        }
        "proposed" if level == Autonomy::Off => {
            if now >= t.answer_by {
                Step::Skip("The plan came too late for an answer tonight.")
            } else if now >= t.card {
                Step::SendCard
            } else {
                Step::Nothing
            }
        }
        "proposed" => Step::AutoArm,
        "awaiting" => Step::ReadCard { expired: now >= t.answer_by },
        "armed" if now >= t.wake => Step::Skip("PPM was not running when the night should have started."),
        "armed" if now >= t.start => Step::Start,
        "running" if now >= t.wake => Step::Finish("Wake time."),
        "running" => Step::Drive,
        _ => Step::Nothing,
    }
}

/// The loop: one tick every 30 seconds for as long as the server runs.
pub(crate) async fn serve(s: Server) {
    let mut every = tokio::time::interval(TICK);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        tick_at(&s, &jiff::Zoned::now()).await;
    }
}

/// One tick at `zoned` (the clock's time; tests move it).
pub(crate) async fn tick_at(s: &Server, zoned: &jiff::Zoned) {
    // A raise a person allowed on Telegram reaches the settings here (a press in PPM applies at once).
    super::raise::apply_now(s).await;
    let key = night_key(zoned);
    let tz = zoned.time_zone().clone();
    let now = zoned.timestamp().as_millisecond();
    let listed = api::db(s.clone(), {
        let key = key.clone();
        move |db| {
            // Every night still open, whatever its evening (PPM may have been down at a wake time), and tonight's
            // place for every project with Overnight on.
            let mut out = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for n in store::open_nights(db)? {
                seen.insert((n.project.clone(), n.night.clone()));
                let settings = store::load_settings(db, &n.project)?;
                out.push((n.project.clone(), settings, Some(n)));
            }
            for (project, settings) in store::enabled_projects(db)? {
                if !seen.contains(&(project.clone(), key.clone())) && store::night_of(db, &project, &key)?.is_none() {
                    out.push((project, settings, None));
                }
            }
            Ok(out)
        }
    })
    .await;
    let Ok(listed) = listed else { return };
    for (project, settings, night) in listed {
        // An open night from an earlier evening (PPM was down at its wake time) is ended by its own times.
        let key = night.as_ref().map_or(key.clone(), |n| n.night.clone());
        let Some(t) = times(&key, &settings, &tz) else { continue };
        let t = match &night {
            Some(n) => Times { wake: n.wake_at, start: n.starts_at, ..t },
            None => t,
        };
        let todo = step(night.as_ref(), &settings, &t, now);
        if let Err(e) = carry_out(s, &project, &settings, &key, &t, night, todo, now).await {
            log_warn!("overnight", "{project}: {e}");
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn carry_out(s: &Server, project: &str, settings: &Settings, key: &str, t: &Times, night: Option<Night>, todo: Step, now: i64) -> Result<(), String> {
    match (todo, night) {
        (Step::Nothing, _) => Ok(()),
        (Step::Plan, None) => plan(s, project, settings, key, t, now).await,
        (Step::Skip(reason), Some(n)) => {
            end_quietly(s, &n, reason).await;
            Ok(())
        }
        (Step::SendCard, Some(n)) => send_evening_card(s, &n, settings).await,
        (Step::AutoArm, Some(n)) => auto_arm(s, &n, settings).await,
        (Step::ReadCard { expired }, Some(n)) => read_evening_card(s, &n, expired).await,
        (Step::Start, Some(n)) => start(s, &n, settings, now).await,
        (Step::Drive, Some(n)) => drive(s, &n, settings, now).await,
        (Step::Finish(reason), Some(n)) => {
            finish(s, &n, "done", reason).await;
            Ok(())
        }
        _ => Ok(()),
    }
}

fn fmt_time(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms)
        .map(|t| t.to_zoned(jiff::tz::TimeZone::system()).strftime("%H:%M").to_string())
        .unwrap_or_default()
}

/// What each level lets a night's chats do, in the words the prompts and cards use.
pub(crate) fn level_rule(level: Autonomy) -> &'static str {
    match level {
        Autonomy::Off | Autonomy::ManagerDecides => {
            "anything on the dangerous list (push, merge into a shared branch, deploy, migrations, production data, \
             deleting data, secrets, messages to people, remote shells, spending) is refused and waits for the user in \
             the morning; prepare everything up to that point and say in NOTES.md what is left to do"
        }
        Autonomy::NoLimits => {
            "No limits is on: you may push, merge, deploy, run migrations and touch production data when the task needs it; \
             each such action is logged for the user. PPM's hard limits still refuse some calls, and nobody can approve \
             one at night"
        }
    }
}

struct Manager {
    session: String,
    provider: String,
}

fn manager_of(db: &rusqlite::Connection, project: &str) -> rusqlite::Result<Option<Manager>> {
    use rusqlite::OptionalExtension;
    db.query_row(
        "SELECT m.session_id,m.provider_id FROM manager_chats m JOIN projects p ON p.path=m.project_key WHERE p.name=?1",
        [project],
        |r| Ok(Manager { session: r.get(0)?, provider: r.get(1)? }),
    )
    .optional()
}

async fn plan(s: &Server, project: &str, settings: &Settings, key: &str, t: &Times, now: i64) -> Result<(), String> {
    let (p, k, level, t2) = (project.to_owned(), key.to_owned(), settings.autonomy, *t);
    let made = api::db(s.clone(), move |db| {
        let manager = manager_of(db, &p)?;
        let path = api::project_path(db, &p)?;
        let night = store::insert_night(db, &p, &k, level, t2.start, t2.wake, now)?;
        if manager.is_none() {
            store::end_night(db, &night.id, "skipped", "This project has no manager chat to plan the night.", now)?;
        }
        Ok((night, manager, path))
    })
    .await
    .map_err(|e| e.1)?;
    let (night, manager, path) = made;
    super::announce(s, project);
    let Some(m) = manager else { return Ok(()) };
    let base = worktree::current_base(&PathBuf::from(&path)).unwrap_or_else(|_| "HEAD".into());
    let text = plan_prompt(project, settings, t, &base);
    let sent = async {
        let chat = crate::chat::socket::open_for_delivery_provider(s.clone(), project.to_owned(), m.session.clone(), &m.provider).await.map_err(|e| e.1)?;
        chat.submit(json!({
            "type": "message",
            "clientMessageId": format!("overnight-plan-{}", night.id),
            "content": text,
            "priority": "later",
            "_systemTurn": true,
            "_unattendedTurn": true,
        }))
        .map_err(|e| e.to_string())
    }
    .await;
    if let Err(e) = sent {
        let id = night.id.clone();
        let reason = format!("PPM could not reach the manager chat: {e}");
        let _ = api::db(s.clone(), move |db| Ok(store::end_night(db, &id, "skipped", &reason, super::now_ms())?)).await;
        super::announce(s, project);
    }
    Ok(())
}

pub(crate) fn plan_prompt(project: &str, s: &Settings, t: &Times, base: &str) -> String {
    let level = s.autonomy;
    let decides = match level {
        Autonomy::Off => "The user approves your plan on a card this evening before anything starts.",
        _ => "Nobody approves this plan: it starts by itself at the start time, so choose carefully.",
    };
    format!(
        "PPM Overnight [{badge}] for {project}: tonight from {start} to {wake}, agents work on this project while the user sleeps, \
         each item in its own git worktree and branch off `{base}`, in a fresh chat that cannot ask anyone anything.\n\n\
         Pick at most {max} items of work for tonight, from this project's open PPM tasks (ppm_task_list) and what you know is \
         pending, and call `overnight_propose` once with them. {decides}\n\n\
         Good items are well defined, testable and finishable in a few hours without the user's answers. At this level \
         {rule}. Each item needs a short `title`, a `why`, and a `brief` a fresh chat can work from alone: the goal, where in the \
         code, how to verify it, and what done means. Name the PPM task in `taskId` when there is one.\n\n\
         If nothing is worth doing tonight, call `overnight_propose` with an empty `items` list.",
        badge = level.badge(),
        start = fmt_time(t.start),
        wake = fmt_time(t.wake),
        max = s.max_items,
        rule = level_rule(level),
    )
}

/// The manager's proposal: replaces any earlier one while the night has not started.
pub(crate) fn propose(db: &rusqlite::Connection, project: &str, key: &str, items: &[NewItem]) -> Result<Night, String> {
    let night = store::night_of(db, project, key).map_err(|e| e.to_string())?;
    let Some(night) = night else {
        return Err("No night is being planned for this project now. PPM asks the manager when it is time.".into());
    };
    if !matches!(night.state.as_str(), "planning" | "proposed") {
        return Err(format!("Tonight's plan can no longer change (the night is {}).", night.state));
    }
    let now = super::now_ms();
    store::replace_items(db, &night.id, items).map_err(|e| e.to_string())?;
    let detail = json!({"items": items.iter().map(|i| &i.title).collect::<Vec<_>>()});
    store::add_event(db, &night.id, None, now, "proposed", &detail).map_err(|e| e.to_string())?;
    if items.is_empty() {
        store::end_night(db, &night.id, "skipped", "The manager found nothing worth doing tonight.", now).map_err(|e| e.to_string())?;
    } else {
        store::move_night(db, &night.id, &["planning", "proposed"], "proposed").map_err(|e| e.to_string())?;
    }
    store::night_by_id(db, &night.id).map_err(|e| e.to_string())?.ok_or_else(|| "the night is gone".into())
}

fn card_payload(n: &Night, level: Autonomy, extra: Value) -> Value {
    let mut p = json!({"detected": true, "overnight": {"nightId": n.id, "night": n.night, "autonomy": level.key(), "badge": level.badge()}});
    if let (Some(o), Some(e)) = (p.as_object_mut(), extra.as_object()) {
        o.extend(e.clone());
    }
    p
}

fn items_list(items: &[Item]) -> String {
    items.iter().enumerate().map(|(i, it)| format!("{}. **{}** — {}", i + 1, it.title, it.why)).collect::<Vec<_>>().join("\n")
}

/// Stores a card and tells every screen; answers its id.
pub(crate) async fn new_card(s: &Server, project: &str, kind: &'static str, title: String, body: String, payload: Value) -> Result<String, String> {
    let p = project.to_owned();
    let (id, card) = api::db(s.clone(), move |db| {
        let key = api::project_path(db, &p)?;
        let id = crate::assistant::card_store::insert(
            db,
            &crate::assistant::card_store::NewCardRow {
                kind,
                project_key: Some(&key),
                session_id: None,
                title: &title,
                body: &body,
                payload: &payload,
                wake: "none",
                at: super::now_ms(),
            },
        )?;
        let card = crate::assistant::card_store::read(db, &id)?;
        Ok((id, card))
    })
    .await
    .map_err(|e| e.1)?;
    if let Some(card) = card {
        let waiting = crate::assistant::card_store::is_waiting(&card);
        crate::assistant::card_store::announce(s, &card, waiting, "created").await;
    }
    Ok(id)
}

async fn night_items(s: &Server, id: &str) -> Result<Vec<Item>, String> {
    let id = id.to_owned();
    api::db(s.clone(), move |db| Ok(store::items(db, &id)?)).await.map_err(|e| e.1)
}

async fn send_evening_card(s: &Server, n: &Night, settings: &Settings) -> Result<(), String> {
    let items = night_items(s, &n.id).await?;
    let level = settings.autonomy.min(n.autonomy);
    let body = format!(
        "{}\n\nStarts {} in separate worktrees, ends {}. {}.\n\n{}",
        items_list(&items),
        fmt_time(n.starts_at),
        fmt_time(n.wake_at),
        capitalise(level_rule(level)),
        level_line(level, settings),
    );
    let options = json!([{"id": CARD_START, "label": "Start tonight"}, {"id": CARD_SKIP, "label": "Not tonight"}]);
    let id = new_card(s, &n.project, "needs_decision", format!("Overnight tonight? [{}]", level.badge()), body, card_payload(n, level, json!({"options": options}))).await?;
    let (nid, cid) = (n.id.clone(), id);
    api::db(s.clone(), move |db| {
        if store::move_night(db, &nid, &["proposed"], "awaiting")? {
            store::set_night_field(db, &nid, "plan_card", &cid)?;
        }
        Ok(())
    })
    .await
    .map_err(|e| e.1)?;
    super::announce(s, &n.project);
    Ok(())
}

/// Tonight's level and who set it when (design §5.4: a level nobody remembers choosing is the risk).
pub(crate) fn level_line(level: Autonomy, settings: &Settings) -> String {
    // Only a press on a card is the user; a request with no AI header may be a chat's own `curl` (review H1).
    let who = |set: &super::settings::LevelSet| match (set.by.as_str(), set.via.as_deref()) {
        ("user", Some("telegram")) => "you (on Telegram)".to_owned(),
        ("user", _) => "you (on a card)".to_owned(),
        ("ai", _) => "an AI chat".to_owned(),
        _ => "a request to Settings or the API, not confirmed on a card".to_owned(),
    };
    match &settings.level_set {
        Some(set) => {
            let when = jiff::Timestamp::from_millisecond(set.at)
                .map(|t| t.to_zoned(jiff::tz::TimeZone::system()).strftime("%Y-%m-%d %H:%M").to_string())
                .unwrap_or_default();
            format!("Level [{}], set by {} on {when}.", level.badge(), who(set))
        }
        None => format!("Level [{}], never changed from the default.", level.badge()),
    }
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

async fn auto_arm(s: &Server, n: &Night, settings: &Settings) -> Result<(), String> {
    let level = settings.autonomy.min(n.autonomy);
    let items = night_items(s, &n.id).await?;
    let nid = n.id.clone();
    let moved = api::db(s.clone(), move |db| {
        let moved = store::move_night(db, &nid, &["proposed"], "armed")?;
        if moved {
            store::set_night_field(db, &nid, "approved_by", &"manager")?;
            store::set_night_field(db, &nid, "approved_at", &super::now_ms())?;
            store::set_night_field(db, &nid, "autonomy", &level.key())?;
            store::add_event(db, &nid, None, super::now_ms(), "armed", &json!({"by": "manager", "autonomy": level.key()}))?;
        }
        Ok(moved)
    })
    .await
    .map_err(|e| e.1)?;
    if !moved {
        return Ok(());
    }
    let body = format!(
        "The manager chose tonight's work; it starts {} and ends {}.\n\n{}\n\n{}. Stop it any time from Settings → Overnight.\n\n{}",
        fmt_time(n.starts_at),
        fmt_time(n.wake_at),
        items_list(&items),
        capitalise(level_rule(level)),
        level_line(level, settings),
    );
    let id = new_card(s, &n.project, "done", format!("Overnight tonight: {} item(s) [{}]", items.len(), level.badge()), body, card_payload(n, level, json!({}))).await?;
    let nid = n.id.clone();
    let _ = api::db(s.clone(), move |db| Ok(store::set_night_field(db, &nid, "plan_card", &id)?)).await;
    super::announce(s, &n.project);
    Ok(())
}

async fn read_evening_card(s: &Server, n: &Night, expired: bool) -> Result<(), String> {
    let Some(card_id) = n.plan_card.clone() else {
        end_quietly(s, n, "The evening card was lost.").await;
        return Ok(());
    };
    let card = api::db(s.clone(), move |db| Ok(crate::assistant::card_store::read(db, &card_id)?)).await.map_err(|e| e.1)?;
    let choice = card.as_ref().filter(|c| c["status"] == "answered").and_then(|c| c["answer"]["choice"]["id"].as_str().map(str::to_owned));
    match choice.as_deref() {
        Some(CARD_START) => {
            let nid = n.id.clone();
            api::db(s.clone(), move |db| {
                if store::move_night(db, &nid, &["awaiting"], "armed")? {
                    store::set_night_field(db, &nid, "approved_by", &"user")?;
                    store::set_night_field(db, &nid, "approved_at", &super::now_ms())?;
                    store::add_event(db, &nid, None, super::now_ms(), "armed", &json!({"by": "user"}))?;
                }
                Ok(())
            })
            .await
            .map_err(|e| e.1)?;
            super::announce(s, &n.project);
        }
        Some(_) => end_quietly(s, n, "You chose not tonight.").await,
        None if card.as_ref().is_some_and(|c| c["status"] != "open") => end_quietly(s, n, "The evening card was closed without starting.").await,
        None if expired => end_quietly(s, n, "Nobody answered the evening card in time.").await,
        None => {}
    }
    Ok(())
}

/// Ends a night that never started any chat: no report card, an event and a journal line.
async fn end_quietly(s: &Server, n: &Night, reason: &str) {
    let (nid, r) = (n.id.clone(), reason.to_owned());
    let ended = api::db(s.clone(), move |db| Ok(store::end_night(db, &nid, "skipped", &r, super::now_ms())?)).await.unwrap_or(false);
    if ended {
        journal_line(s, &n.project, &format!("- Overnight [{}] skipped: {reason}", n.autonomy.badge()));
        super::announce(s, &n.project);
    }
}

fn budget_settings(s: &Settings) -> BudgetSettings {
    BudgetSettings { weekly_cap: s.weekly_cap / 100.0, morning_reserve: s.morning_reserve / 100.0, five_hour_stop: s.five_hour_stop / 100.0 }
}

fn window(v: &Value) -> Option<Window> {
    let used = v["utilization"].as_f64()?;
    let resets_at = v["resetsAt"].as_str().and_then(|t| t.parse::<jiff::Timestamp>().ok()).map(|t| t.as_millisecond());
    Some(Window { used, resets_at })
}

/// An account's latest usage as the budget reads it. An account with no weekly window (an API key) counts as
/// pay-as-you-go: never used at night.
pub(crate) fn account_use(id: &str, usage: &Value) -> AccountUse {
    let weekly = window(&usage["weekly"]);
    AccountUse { id: id.to_owned(), provider: "claude".into(), five_hour: window(&usage["session"]), weekly, pay_as_you_go: weekly.is_none() }
}

/// The weekly share per day this account's user spends by day, from PPM's own usage readings of the last 14 days.
fn daytime_need_of(db: &rusqlite::Connection, id: &str, tz: &jiff::tz::TimeZone) -> rusqlite::Result<Option<f64>> {
    let mut q = db.prepare("SELECT recorded_at,usage FROM managed_usage WHERE account_id=?1 AND recorded_at >= datetime('now','-14 days') ORDER BY id")?;
    let rows = q.query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut samples = Vec::new();
    for row in rows {
        let (at, raw) = row?;
        let Ok(t) = jiff::civil::DateTime::strptime("%Y-%m-%d %H:%M:%S", &at).and_then(|d| d.to_zoned(jiff::tz::TimeZone::UTC)) else { continue };
        let local = t.with_time_zone(tz.clone());
        let Some(weekly) = serde_json::from_str::<Value>(&raw).ok().and_then(|u| u["weekly"]["utilization"].as_f64()) else { continue };
        let day = local.date().since(jiff::civil::date(2000, 1, 1)).map(|s| i64::from(s.get_days())).unwrap_or(0);
        samples.push(budget::Sample { at: t.timestamp().as_millisecond(), local_day: day, local_hour: local.hour() as u8, weekly_used: weekly });
    }
    Ok(budget::daytime_need(&samples))
}

/// Every Claude account with its latest usage, read again from Anthropic when older than [`USAGE_FRESH_MS`].
async fn accounts_now(s: &Server) -> Vec<(AccountUse, Option<f64>)> {
    let rows = api::db(s.clone(), |db| crate::accounts::store::all(db, "claude")).await.unwrap_or_default();
    let tz = jiff::tz::TimeZone::system();
    let mut out = Vec::new();
    for row in rows {
        let Some(id) = row["id"].as_str().map(str::to_owned) else { continue };
        if row["status"] == "disabled" || row["reauthRequired"] == true {
            continue;
        }
        let i = id.clone();
        let latest = api::db(s.clone(), move |db| crate::accounts::claude_usage::latest(db, &i)).await.unwrap_or(json!({}));
        let fetched = latest["lastFetchedAt"].as_str().and_then(|t| t.parse::<jiff::Timestamp>().ok()).map(|t| t.as_millisecond());
        let usage = if fetched.is_none_or(|f| super::now_ms() - f > USAGE_FRESH_MS) {
            // `sample` stores the fresh reading; read it back as every other path does.
            let _ = crate::accounts::claude_usage::sample(s.clone(), id.clone()).await;
            let i = id.clone();
            api::db(s.clone(), move |db| crate::accounts::claude_usage::latest(db, &i)).await.unwrap_or(latest)
        } else {
            latest
        };
        let (i, tz2) = (id.clone(), tz.clone());
        let need = api::db(s.clone(), move |db| Ok(daytime_need_of(db, &i, &tz2)?)).await.ok().flatten();
        out.push((account_use(&id, &usage), need));
    }
    out
}

fn allowance_json(a: &Allowance) -> Value {
    json!({"accountId": a.account_id, "allow": a.allow, "startWeekly": a.start_weekly, "reason": format!("{:?}", a.reason)})
}

fn allowance_from(v: &Value) -> Option<Allowance> {
    Some(Allowance {
        account_id: v["accountId"].as_str()?.to_owned(),
        allow: v["allow"].as_f64()?,
        start_weekly: v["startWeekly"].as_f64()?,
        reason: budget::AllowReason::WouldExpire,
    })
}

/// The account a new run goes on: allowed tonight, may run now, the most allowance left.
fn pick_account<'a>(accounts: &'a [(AccountUse, Option<f64>)], allowances: &[Allowance], wake: i64, b: &BudgetSettings) -> Option<&'a AccountUse> {
    accounts
        .iter()
        .filter_map(|(acc, _)| {
            let a = allowances.iter().find(|a| a.account_id == acc.id)?;
            (budget::check(acc, a, wake, b) == RunCheck::Go).then(|| {
                let spent = acc.weekly.map_or(0.0, |w| w.used - a.start_weekly);
                (acc, a.allow - spent)
            })
        })
        .max_by(|x, y| x.1.total_cmp(&y.1))
        .map(|(acc, _)| acc)
}

async fn start(s: &Server, n: &Night, settings: &Settings, now: i64) -> Result<(), String> {
    let b = budget_settings(settings);
    let accounts = accounts_now(s).await;
    let allowances: Vec<Allowance> = accounts.iter().map(|(acc, need)| budget::allowance(acc, *need, now, &b)).collect();
    let usable = allowances.iter().any(|a| a.allow > 0.0);
    let budget = json!({"allowances": allowances.iter().map(allowance_json).collect::<Vec<_>>(), "at": now});
    let nid = n.id.clone();
    let moved = api::db(s.clone(), move |db| {
        let moved = store::move_night(db, &nid, &["armed"], "running")?;
        if moved {
            store::set_night_field(db, &nid, "budget", &budget.to_string())?;
            store::add_event(db, &nid, None, super::now_ms(), "running", &budget)?;
        }
        Ok(moved)
    })
    .await
    .map_err(|e| e.1)?;
    if !moved {
        return Ok(());
    }
    super::announce(s, &n.project);
    if !usable {
        let n = reload(s, &n.id).await?;
        finish(s, &n, "done", "No account has weekly headroom to spare tonight.").await;
        return Ok(());
    }
    let n = reload(s, &n.id).await?;
    drive(s, &n, settings, now).await
}

async fn reload(s: &Server, id: &str) -> Result<Night, String> {
    let id = id.to_owned();
    api::db(s.clone(), move |db| Ok(store::night_by_id(db, &id)?)).await.map_err(|e| e.1)?.ok_or_else(|| "the night is gone".into())
}

async fn save_item(s: &Server, item: &Item) {
    let it = item.clone();
    if let Err(e) = api::db(s.clone(), move |db| Ok(store::update_item(db, &it)?)).await {
        log_warn!("overnight", "could not save item {}: {}", item.id, e.1);
    }
}

async fn event(s: &Server, n: &Night, item: Option<&str>, kind: &'static str, detail: Value) {
    let (nid, iid) = (n.id.clone(), item.map(str::to_owned));
    let _ = api::db(s.clone(), move |db| Ok(store::add_event(db, &nid, iid.as_deref(), super::now_ms(), kind, &detail)?)).await;
}

/// One tick of a running night: checkpoint and judge every chat that went idle, nudge or close it, start the next
/// items while there is room, and end the night early when nothing is left.
async fn drive(s: &Server, n: &Night, settings: &Settings, now: i64) -> Result<(), String> {
    let b = budget_settings(settings);
    let allowances: Vec<Allowance> =
        n.budget["allowances"].as_array().map(|a| a.iter().filter_map(allowance_from).collect()).unwrap_or_default();
    let mut items = night_items(s, &n.id).await?;
    let accounts = accounts_now(s).await;
    for item in items.iter_mut().filter(|i| i.state == "running") {
        let Some(session) = item.session_id.clone() else { continue };
        let acc = accounts.iter().find(|(a, _)| Some(&a.id) == item.account_id.as_ref()).map(|(a, _)| a);
        let allowed = acc.and_then(|a| allowances.iter().find(|x| x.account_id == a.id).map(|x| (a, x)));
        let check = allowed.map(|(a, x)| budget::check(a, x, n.wake_at, &b));
        if s.chats.phase(&n.project, &session)["running"] == true {
            // Checked every tick during a turn, not only before the next: a turn that spends past the allowance or
            // into a full window is stopped now. The next tick, with the chat idle, checkpoints it and decides.
            if !matches!(check, Some(RunCheck::Go)) {
                let reason = match &check {
                    Some(RunCheck::Done(r)) => r.clone(),
                    Some(RunCheck::WaitUntil(at)) => format!("waiting for a window to reset at {}", fmt_time(*at)),
                    _ => "its account is no longer available tonight".to_owned(),
                };
                if s.chats.cancel_by(&n.project, &session, "overnight").is_ok() {
                    event(s, n, Some(item.id.as_str()), "budget_cancel", json!({"reason": reason})).await;
                }
            }
            continue;
        }
        let last = item.result["lastNudgeAt"].as_i64().unwrap_or(0);
        if now - last < NUDGE_GAP_MS {
            continue;
        }
        let dir = PathBuf::from(item.worktree.clone().unwrap_or_default());
        save_checkpoint(s, n, item, &dir).await;
        let done = tokio::fs::read_to_string(dir.join("DONE.md")).await.ok();
        if let Some(text) = done {
            item.state = if text.trim_start().starts_with("BLOCKED") { "needs_you".into() } else { "done".into() };
            item.result["done"] = json!(text.chars().take(2000).collect::<String>());
            save_item(s, item).await;
            event(s, n, Some(item.id.as_str()), "item_done", json!({"state": item.state})).await;
            continue;
        }
        if item.runs >= MAX_RUNS {
            item.state = "failed".into();
            item.result["reason"] = json!(format!("No DONE.md after {MAX_RUNS} turns."));
            save_item(s, item).await;
            event(s, n, Some(item.id.as_str()), "item_failed", item.result.clone()).await;
            continue;
        }
        match check {
            Some(RunCheck::Go) => nudge(s, n, item, now).await,
            Some(RunCheck::WaitUntil(_)) => {}
            Some(RunCheck::Done(reason)) => {
                item.state = "stopped".into();
                item.result["reason"] = json!(reason);
                save_item(s, item).await;
                event(s, n, Some(item.id.as_str()), "item_stopped", item.result.clone()).await;
            }
            None => {
                item.state = "stopped".into();
                item.result["reason"] = json!("Its account is no longer available tonight.");
                save_item(s, item).await;
            }
        }
    }
    let running = items.iter().filter(|i| i.state == "running").count();
    let room = (settings.max_children as usize).saturating_sub(running);
    for item in items.iter_mut().filter(|i| i.state == "pending").take(room) {
        let Some(acc) = pick_account(&accounts, &allowances, n.wake_at, &b) else { break };
        launch(s, n, settings, item, &acc.id, now).await;
    }
    if items.iter().all(|i| !matches!(i.state.as_str(), "pending" | "running")) {
        finish(s, n, "done", "Every item is finished.").await;
    } else if running == 0 && items.iter().all(|i| i.state != "running") && pick_account(&accounts, &allowances, n.wake_at, &b).is_none() {
        let waiting = accounts.iter().any(|(a, _)| {
            allowances.iter().find(|x| x.account_id == a.id).is_some_and(|x| matches!(budget::check(a, x, n.wake_at, &b), RunCheck::WaitUntil(_)))
        });
        if !waiting {
            finish(s, n, "done", "Tonight's budget is spent.").await;
        }
    }
    super::announce(s, &n.project);
    Ok(())
}

async fn save_checkpoint(s: &Server, n: &Night, item: &mut Item, dir: &std::path::Path) {
    let (d, msg) = (dir.to_owned(), format!("overnight: {} (turn {})", item.slug, item.runs));
    let branch = item.branch.clone().unwrap_or_default();
    let saved = tokio::task::spawn_blocking(move || worktree::checkpoint(&d, &branch, &msg)).await.unwrap_or(Checkpoint::Failed("the checkpoint did not run".into()));
    match saved {
        Checkpoint::Saved { sha, left_out } => {
            if !left_out.is_empty() {
                let mut all: Vec<String> = item.result["leftOut"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()).unwrap_or_default();
                all.extend(left_out.iter().cloned());
                all.sort();
                all.dedup();
                item.result["leftOut"] = json!(all);
            }
            event(s, n, Some(item.id.as_str()), "checkpoint", json!({"sha": sha, "leftOut": left_out})).await;
        }
        Checkpoint::NothingNew => {}
        Checkpoint::Failed(e) => {
            item.result["checkpointError"] = json!(e);
            event(s, n, Some(item.id.as_str()), "checkpoint_failed", json!({"error": e})).await;
        }
    }
}

/// Makes the item's worktree and chat, binds it to `account`, and sends its first turn.
async fn launch(s: &Server, n: &Night, settings: &Settings, item: &mut Item, account: &str, now: i64) {
    let level = settings.autonomy.min(n.autonomy);
    let p = n.project.clone();
    let Ok(repo) = api::db(s.clone(), move |db| api::project_path(db, &p)).await else { return };
    let repo = PathBuf::from(repo);
    let dir = worktree::item_dir(&s.home, &n.project, &n.night, &item.slug);
    let branch = worktree::branch_name(&n.night, &item.slug);
    let made = {
        let (r, d, b) = (repo.clone(), dir.clone(), branch.clone());
        tokio::task::spawn_blocking(move || {
            let base = worktree::current_base(&r)?;
            let sha = worktree::create(&r, &d, &b, &base, worktree::MIN_FREE_BYTES)?;
            Ok::<_, String>((base, sha))
        })
        .await
        .unwrap_or_else(|_| Err("the worktree could not be made".into()))
    };
    let (base, sha) = match made {
        Ok(v) => v,
        Err(e) => {
            item.state = "failed".into();
            item.result["reason"] = json!(format!("No worktree: {e}"));
            save_item(s, item).await;
            event(s, n, Some(item.id.as_str()), "item_failed", item.result.clone()).await;
            return;
        }
    };
    item.base_sha = Some(sha);
    item.branch = Some(branch.clone());
    item.worktree = Some(dir.to_string_lossy().into_owned());
    let (p, title, acc) = (n.project.clone(), format!("Overnight: {}", item.title), account.to_owned());
    let made = api::db(s.clone(), move |db| {
        let tx = db.transaction()?;
        let (id, _) = crate::schedules::providers::insert_provider_session(&tx, &p, &title, "claude")?;
        crate::accounts::bind(&tx, &id, "claude", &acc)?;
        tx.commit()?;
        Ok(id)
    })
    .await;
    let session = match made {
        Ok(id) => id,
        Err(e) => {
            item.state = "failed".into();
            item.result["reason"] = json!(format!("No chat: {}", e.1));
            save_item(s, item).await;
            return;
        }
    };
    item.session_id = Some(session.clone());
    item.account_id = Some(account.to_owned());
    item.state = "running".into();
    item.runs = 1;
    item.result["lastNudgeAt"] = json!(now);
    // Saved before the chat opens: the policy hook finds its night by this row.
    save_item(s, item).await;
    event(s, n, Some(item.id.as_str()), "item_started", json!({"session": session, "branch": branch, "account": account})).await;
    let text = item_prompt(item, &dir, &branch, &base, level, n.wake_at);
    let sent = async {
        let chat = crate::chat::socket::open_for_delivery_in(s.clone(), n.project.clone(), session.clone(), dir.clone()).await.map_err(|e| e.1)?;
        chat.submit(json!({
            "type": "message",
            "clientMessageId": format!("overnight-run-{}-1", item.id),
            "content": text,
            "permissionMode": "bypassPermissions",
            "_systemTurn": true,
            "_unattendedTurn": true,
        }))
        .map_err(|e| e.to_string())
    }
    .await;
    if let Err(e) = sent {
        item.state = "failed".into();
        item.result["reason"] = json!(format!("The chat did not start: {e}"));
        save_item(s, item).await;
    }
}

async fn nudge(s: &Server, n: &Night, item: &mut Item, now: i64) {
    let Some(session) = item.session_id.clone() else { return };
    let dir = PathBuf::from(item.worktree.clone().unwrap_or_default());
    item.runs += 1;
    item.result["lastNudgeAt"] = json!(now);
    save_item(s, item).await;
    let text = format!(
        "PPM Overnight: your work so far is committed. Continue with the task until it is done and verified, then write DONE.md. \
         It is {} now; the night ends at {}. If you are blocked, write the blocker in NOTES.md and start DONE.md with `BLOCKED:`.",
        fmt_time(now),
        fmt_time(n.wake_at)
    );
    let sent = async {
        let chat = crate::chat::socket::open_for_delivery_in(s.clone(), n.project.clone(), session, dir).await.map_err(|e| e.1)?;
        chat.submit(json!({
            "type": "message",
            "clientMessageId": format!("overnight-run-{}-{}", item.id, item.runs),
            "content": text,
            "permissionMode": "bypassPermissions",
            "_systemTurn": true,
            "_unattendedTurn": true,
        }))
        .map_err(|e| e.to_string())
    }
    .await;
    if let Err(e) = sent {
        log_warn!("overnight", "{}: could not continue {}: {e}", n.project, item.slug);
    }
}

pub(crate) fn item_prompt(item: &Item, dir: &std::path::Path, branch: &str, base: &str, level: Autonomy, wake: i64) -> String {
    format!(
        "PPM Overnight [{badge}]. You work alone tonight while the user sleeps; nobody can answer a question or a card until \
         morning, and the night ends at {wake}.\n\n\
         Work only in this folder: `{dir}`. It is a git worktree on branch `{branch}`, made from `{base}`. PPM commits your \
         work here after every turn, so do not commit, push or switch branches yourself. At this level {rule}.\n\n\
         ## Task: {title}\n\nWhy: {why}\n\n{brief}\n\n\
         ## How to work\n\
         - Keep NOTES.md in the folder: what you did, the decisions you made and why, and what you could not do.\n\
         - When something needs the user's call, do not ask: pick the safer option, and write it in NOTES.md under \
         `## Questions` with `Source: guess`.\n\
         - Run the tests that cover your change and say in NOTES.md which ones and how they went.\n\
         - When the task is done and verified, write DONE.md with a summary of three lines at most. If you are blocked, \
         write the blocker in NOTES.md and start DONE.md with `BLOCKED:`.",
        badge = level.badge(),
        wake = fmt_time(wake),
        dir = dir.display(),
        rule = level_rule(level),
        title = item.title,
        why = item.why,
        brief = item.brief,
    )
}

/// Ends a night: stops its chats, commits what they left, writes the morning report and the journal lines. Ending a
/// night that already ended does nothing.
pub(crate) async fn finish(s: &Server, night: &Night, state: &'static str, reason: &str) {
    let Ok(n) = reload(s, &night.id).await else { return };
    if matches!(n.state.as_str(), "done" | "skipped" | "stopped") {
        return;
    }
    if n.state != "running" {
        end_quietly(s, &n, reason).await;
        return;
    }
    let mut items = night_items(s, &n.id).await.unwrap_or_default();
    for item in items.iter_mut().filter(|i| i.state == "running") {
        if let Some(session) = &item.session_id {
            let _ = s.chats.cancel(&n.project, session);
        }
    }
    // Give the stopped turns a moment to write their last files before the final commit.
    tokio::time::sleep(Duration::from_secs(3)).await;
    for item in items.iter_mut() {
        let Some(dir) = item.worktree.clone().map(PathBuf::from) else { continue };
        if item.state == "running" {
            save_checkpoint(s, &n, item, &dir).await;
            item.state = "stopped".into();
            item.result["reason"] = json!(reason);
        }
        if let Some(base) = item.base_sha.clone() {
            let d = dir.clone();
            item.result["diffStat"] = json!(tokio::task::spawn_blocking(move || worktree::diff_stat(&d, &base)).await.unwrap_or_default());
        }
        save_item(s, item).await;
    }
    let (nid, r) = (n.id.clone(), reason.to_owned());
    let ended = api::db(s.clone(), move |db| Ok(store::end_night(db, &nid, state, &r, super::now_ms())?)).await.unwrap_or(false);
    if !ended {
        return;
    }
    let nid = n.id.clone();
    let events = api::db(s.clone(), move |db| {
        Ok((store::events(db, &nid, Some(&["deferred"]))?, store::events(db, &nid, Some(&["outbound"]))?, store::events(db, &nid, Some(&["refused"]))?))
    })
    .await
    .unwrap_or_default();
    let (title, body) = report(&n, &items, &events.0, &events.1, events.2.len(), reason);
    let level = n.autonomy;
    let mut payload = card_payload(&n, level, json!({"report": true}));
    payload["overnight"]["outcome"] = json!(report_outcome(&items, &events.0));
    if let Ok(id) = new_card(s, &n.project, "done", title, body, payload).await {
        let nid = n.id.clone();
        let _ = api::db(s.clone(), move |db| Ok(store::set_night_field(db, &nid, "report_card", &id)?)).await;
    }
    for line in journal_lines(&n, &items, &events.0, &events.1) {
        journal_line(s, &n.project, &line);
    }
    super::announce(s, &n.project);
}

/// The morning report: what waits for the user first, then each item, then what was done outside the worktrees.
/// What the morning card's pill says (review M3): a night is *done* only when every item is done and nothing waits.
pub(crate) fn report_outcome(items: &[Item], waiting: &[Value]) -> &'static str {
    let done = items.iter().filter(|i| i.state == "done").count();
    if !waiting.is_empty() || items.iter().any(|i| i.state == "needs_you") {
        "waiting"
    } else if done == items.len() {
        "done"
    } else if done == 0 {
        "not_done"
    } else {
        "partly"
    }
}

pub(crate) fn report(n: &Night, items: &[Item], waiting: &[Value], outbound: &[Value], refused: usize, reason: &str) -> (String, String) {
    let level = n.autonomy;
    let done = items.iter().filter(|i| i.state == "done").count();
    let title = format!("Overnight report [{}]: {done} of {} done", level.badge(), items.len());
    let mut body = String::new();
    if !waiting.is_empty() {
        body.push_str("## Waiting for you\n");
        for w in waiting {
            let d = &w["detail"];
            let cats = d["categories"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).unwrap_or_default();
            body.push_str(&format!("- {} — `{}` ({})\n", d["branch"].as_str().unwrap_or("?"), d["call"].as_str().unwrap_or("").chars().take(160).collect::<String>(), cats));
        }
        body.push('\n');
    }
    body.push_str("## Items\n");
    for i in items {
        let what = match i.state.as_str() {
            "done" => "done",
            "needs_you" => "blocked, needs you",
            "failed" => "failed",
            "stopped" => "stopped",
            "running" => "still running",
            _ => "not started",
        };
        body.push_str(&format!("- **{}** — {what}", i.title));
        if let Some(b) = &i.branch {
            body.push_str(&format!(" · `{b}`"));
        }
        if let Some(d) = i.result["diffStat"].as_str().filter(|d| !d.is_empty()) {
            body.push_str(&format!(" · {d}"));
        }
        if let Some(r) = i.result["reason"].as_str() {
            body.push_str(&format!(" · {r}"));
        }
        if let Some(t) = i.result["done"].as_str() {
            body.push_str(&format!("\n  {}", t.lines().take(3).collect::<Vec<_>>().join(" / ")));
        }
        if let Some(l) = i.result["leftOut"].as_array().filter(|l| !l.is_empty()) {
            body.push_str(&format!("\n  Left out of the commits: {}", l.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")));
        }
        body.push('\n');
    }
    if !outbound.is_empty() {
        body.push_str("\n## Done outside the worktrees (No limits)\n");
        for o in outbound {
            let d = &o["detail"];
            let cats = d["categories"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).unwrap_or_default();
            body.push_str(&format!("- {cats}: `{}`\n", d["call"].as_str().unwrap_or("").chars().take(160).collect::<String>()));
        }
    }
    if refused > 0 {
        body.push_str(&format!("\n{refused} call(s) were refused by PPM's limits; the night's page lists them.\n"));
    }
    body.push_str(&format!("\nEnded: {reason}"));
    (title, body)
}

fn journal_lines(n: &Night, items: &[Item], waiting: &[Value], outbound: &[Value]) -> Vec<String> {
    let done = items.iter().filter(|i| i.state == "done").count();
    let mut lines = vec![format!(
        "- Overnight [{}]: {done} of {} item(s) done, {} waiting for you, {} outbound action(s).",
        n.autonomy.badge(),
        items.len(),
        waiting.len(),
        outbound.len()
    )];
    for i in items.iter().filter(|i| i.branch.is_some()) {
        lines.push(format!("- Overnight [{}] {}: {} on `{}`", n.autonomy.badge(), i.title, i.state, i.branch.as_deref().unwrap_or("")));
    }
    lines
}

/// Adds one line to the Log section of today's journal page of `project`, as PPM.
pub(crate) fn journal_line(s: &Server, project: &str, line: &str) {
    let (s2, p, line) = (s.clone(), project.to_owned(), line.to_owned());
    tokio::spawn(async move {
        let day = jiff::Zoned::now().date().to_string();
        let d = day.clone();
        let wrote = api::db(s2.clone(), move |db| {
            let key = api::project_path(db, &p)?;
            let actor = json!({"kind": "ppm", "label": "PPM Overnight"});
            let (_, changed) = crate::journal::write::change(db, &key, &d, &actor, "append", |prev| crate::journal::sections::append_to_section(prev, "## Log", &line))
                .map_err(api::bad)?;
            Ok((p, changed))
        })
        .await;
        if let Ok((p, true)) = wrote {
            let _ = s2.events.send(json!({"type": "journal:changed", "project": p, "day": day}).to_string());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tz() -> jiff::tz::TimeZone {
        jiff::tz::TimeZone::get("Asia/Ho_Chi_Minh").unwrap()
    }

    fn at(s: &str) -> i64 {
        jiff::civil::DateTime::strptime("%Y-%m-%d %H:%M", s).unwrap().to_zoned(tz()).unwrap().timestamp().as_millisecond()
    }

    fn night(state: &str, level: Autonomy) -> Night {
        Night {
            id: "n".into(),
            project: "p".into(),
            night: "2026-12-15".into(),
            state: state.into(),
            autonomy: level,
            starts_at: at("2026-12-15 23:30"),
            wake_at: at("2026-12-16 07:30"),
            plan_card: None,
            report_card: None,
            budget: Value::Null,
            approved_by: None,
            created_at: 0,
            ended_at: None,
            end_reason: None,
        }
    }

    fn on(level: Autonomy) -> Settings {
        Settings { enabled: true, autonomy: level, ..Settings::default() }
    }

    #[test]
    fn the_night_key_is_the_evening() {
        let z = |s: &str| jiff::civil::DateTime::strptime("%Y-%m-%d %H:%M", s).unwrap().to_zoned(tz()).unwrap();
        assert_eq!(night_key(&z("2026-12-15 21:30")), "2026-12-15");
        assert_eq!(night_key(&z("2026-12-16 03:00")), "2026-12-15");
        assert_eq!(night_key(&z("2026-12-16 12:00")), "2026-12-16");
        let t = times("2026-12-15", &Settings::default(), &tz()).unwrap();
        assert_eq!(t.plan, at("2026-12-15 21:30"));
        assert_eq!(t.answer_by, at("2026-12-16 00:30"));
        assert_eq!(t.start, at("2026-12-15 23:30"));
        assert_eq!(t.wake, at("2026-12-16 07:30"));
    }

    #[test]
    fn off_waits_for_the_evening_card() {
        let s = on(Autonomy::Off);
        let t = times("2026-12-15", &s, &tz()).unwrap();
        assert_eq!(step(None, &s, &t, at("2026-12-15 21:00")), Step::Nothing);
        assert_eq!(step(None, &s, &t, at("2026-12-15 21:30")), Step::Plan);
        // Too late to plan once the start time passed.
        assert_eq!(step(None, &s, &t, at("2026-12-15 23:45")), Step::Nothing);
        let proposed = night("proposed", Autonomy::Off);
        assert_eq!(step(Some(&proposed), &s, &t, at("2026-12-15 21:50")), Step::Nothing);
        assert_eq!(step(Some(&proposed), &s, &t, at("2026-12-15 22:00")), Step::SendCard);
        assert_eq!(step(Some(&proposed), &s, &t, at("2026-12-16 00:31")), Step::Skip("The plan came too late for an answer tonight."));
        let awaiting = night("awaiting", Autonomy::Off);
        assert_eq!(step(Some(&awaiting), &s, &t, at("2026-12-15 22:10")), Step::ReadCard { expired: false });
        assert_eq!(step(Some(&awaiting), &s, &t, at("2026-12-16 00:30")), Step::ReadCard { expired: true });
    }

    #[test]
    fn manager_decides_arms_without_a_card() {
        let s = on(Autonomy::ManagerDecides);
        let t = times("2026-12-15", &s, &tz()).unwrap();
        let proposed = night("proposed", Autonomy::ManagerDecides);
        assert_eq!(step(Some(&proposed), &s, &t, at("2026-12-15 21:40")), Step::AutoArm);
        let planning = night("planning", Autonomy::ManagerDecides);
        assert_eq!(step(Some(&planning), &s, &t, at("2026-12-15 23:00")), Step::Nothing);
        assert_eq!(step(Some(&planning), &s, &t, at("2026-12-15 23:30")), Step::Skip("The manager proposed no work for tonight."));
        // Lowered to Off after the night was made: the card is back.
        let lowered = on(Autonomy::Off);
        assert_eq!(step(Some(&proposed), &lowered, &t, at("2026-12-15 22:05")), Step::SendCard);
        // A night made at Off never rises because the settings did.
        let made_off = night("proposed", Autonomy::Off);
        assert_eq!(step(Some(&made_off), &s, &t, at("2026-12-15 22:05")), Step::SendCard);
    }

    #[test]
    fn running_ends_at_wake_or_when_switched_off() {
        let s = on(Autonomy::ManagerDecides);
        let t = times("2026-12-15", &s, &tz()).unwrap();
        let armed = night("armed", Autonomy::ManagerDecides);
        assert_eq!(step(Some(&armed), &s, &t, at("2026-12-15 23:00")), Step::Nothing);
        assert_eq!(step(Some(&armed), &s, &t, at("2026-12-15 23:30")), Step::Start);
        assert_eq!(step(Some(&armed), &s, &t, at("2026-12-16 07:31")), Step::Skip("PPM was not running when the night should have started."));
        let running = night("running", Autonomy::ManagerDecides);
        assert_eq!(step(Some(&running), &s, &t, at("2026-12-16 03:00")), Step::Drive);
        assert_eq!(step(Some(&running), &s, &t, at("2026-12-16 07:30")), Step::Finish("Wake time."));
        let off = Settings { enabled: false, ..s.clone() };
        assert_eq!(step(Some(&running), &off, &t, at("2026-12-16 03:00")), Step::Finish("Overnight was switched off for this project."));
        assert_eq!(step(Some(&armed), &off, &t, at("2026-12-15 23:00")), Step::Skip("Overnight was switched off for this project."));
        assert_eq!(step(None, &off, &t, at("2026-12-15 21:30")), Step::Nothing);
    }

    #[test]
    fn proposals_change_only_before_the_night_runs() {
        let db = store::memory_db();
        let item = |t: &str| NewItem { slug: worktree::safe(t), kind: "task".into(), title: t.into(), why: "w".into(), brief: "b".into(), task_id: None };
        assert!(propose(&db, "p", "2026-12-15", &[item("A")]).is_err());
        store::insert_night(&db, "p", "2026-12-15", Autonomy::Off, 1, 2, 0).unwrap();
        let n = propose(&db, "p", "2026-12-15", &[item("A"), item("B")]).unwrap();
        assert_eq!(n.state, "proposed");
        let n = propose(&db, "p", "2026-12-15", &[item("C")]).unwrap();
        assert_eq!(store::items(&db, &n.id).unwrap().iter().map(|i| i.title.as_str()).collect::<Vec<_>>(), vec!["C"]);
        store::move_night(&db, &n.id, &["proposed"], "armed").unwrap();
        assert!(propose(&db, "p", "2026-12-15", &[item("D")]).unwrap_err().contains("armed"));
        store::insert_night(&db, "q", "2026-12-15", Autonomy::Off, 1, 2, 0).unwrap();
        assert_eq!(propose(&db, "q", "2026-12-15", &[]).unwrap().state, "skipped");
    }

    #[test]
    fn api_key_accounts_are_never_used() {
        let a = account_use("k", &json!({}));
        assert!(a.pay_as_you_go);
        let a = account_use("o", &json!({"session": {"utilization": 0.1}, "weekly": {"utilization": 0.4, "resetsAt": "2026-12-18T00:00:00Z"}}));
        assert!(!a.pay_as_you_go);
        assert_eq!(a.weekly.unwrap().resets_at, Some("2026-12-18T00:00:00Z".parse::<jiff::Timestamp>().unwrap().as_millisecond()));
    }

    #[test]
    fn the_report_puts_waiting_first_and_logs_outbound() {
        let n = night("running", Autonomy::NoLimits);
        let item = Item {
            id: "i".into(),
            night_id: "n".into(),
            position: 0,
            slug: "a".into(),
            kind: "task".into(),
            title: "Fix A".into(),
            why: "w".into(),
            brief: "b".into(),
            task_id: None,
            base_sha: None,
            branch: Some("overnight/20261215/a".into()),
            worktree: None,
            session_id: None,
            account_id: None,
            state: "done".into(),
            runs: 2,
            result: json!({"diffStat": "2 files changed", "done": "Fixed A\nTests pass"}),
        };
        let waiting = vec![json!({"detail": {"branch": "overnight/20261215/a", "call": "git push origin x", "categories": ["push"]}})];
        let outbound = vec![json!({"detail": {"call": "kubectl apply -f x", "categories": ["deploy"]}})];
        let (title, body) = report(&n, &[item.clone()], &waiting, &outbound, 1, "Wake time.");
        assert_eq!(title, "Overnight report [No limits]: 1 of 1 done");
        assert!(body.find("## Waiting for you").unwrap() < body.find("## Items").unwrap());
        assert!(body.contains("git push origin x"));
        assert!(body.contains("deploy: `kubectl apply -f x`"));
        assert!(body.contains("2 files changed"));
        assert!(body.contains("1 call(s) were refused"));
        let lines = journal_lines(&n, &[item], &waiting, &outbound);
        assert!(lines[0].contains("[No limits]") && lines[0].contains("1 outbound"));
    }

    #[test]
    fn prompts_carry_the_level() {
        let s = on(Autonomy::ManagerDecides);
        let t = times("2026-12-15", &s, &tz()).unwrap();
        let p = plan_prompt("nesku", &s, &t, "main");
        assert!(p.contains("[Manager decides]") && p.contains("overnight_propose") && p.contains("waits for the user"));
        let s = on(Autonomy::NoLimits);
        assert!(plan_prompt("nesku", &s, &t, "main").contains("No limits is on"));
    }
}
