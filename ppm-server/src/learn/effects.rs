//! Effect lines and retire cards (ppm/154 phase C). Once a day PPM compares each lesson in force with the runs before
//! it: SQL over `run_outcomes`, no model and no tokens. The answer is a line on the lesson ("Since Dec 15 · 23 runs ·
//! rough 31% → 12% · corrections 6 → 1 · probably helped") and, for a lesson that seems to hurt or is never used, a
//! retire card asking the person (Remove / Keep / Lock). Nothing is ever removed without that press.
//!
//! - **Scope.** An agent's own rules count that agent's runs; project rules and memory count the project's runs a
//!   person started (`PERSON_ORIGINS`) and spec runs. Cancelled runs are not counted.
//! - **Windows.** Before: the last 20 runs, none older than 30 days before adoption. After: the first 20 runs since,
//!   so a lesson's verdict settles once it has them and later lessons cannot confound it for ever.
//!   For memory only the runs that read the memory count after ([`in_force_json`] records them per run). An agent's
//!   own rules belong to the chat they were learned in (`source_session`), whatever target the reviewer first picked.
//! - **Verdicts.** Never "helped" without "probably": an invented attribution would poison what PPM keeps.

use super::items;
use crate::assistant::card_store;
use crate::{api, Server};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// Runs in each window.
const WINDOW_RUNS: i64 = 20;
/// The before window reaches back at most this far from adoption.
const BEFORE_MS: i64 = 30 * DAY_MS;
/// Fewer runs after than this: too early to tell.
const TOO_EARLY: i64 = 10;
/// A memory never read in this many runs since is unused.
const UNUSED_AFTER: i64 = 20;
/// An unused lesson gets a retire card from this many runs on.
const RETIRE_UNUSED_AFTER: i64 = 40;
/// Another lesson adopted in the same scope this close in time (or before the after window starts) makes the
/// comparison meaningless.
const CONFOUND_MS: i64 = 3 * DAY_MS;
/// How far the rough+failed rate must move (absolute) to say anything.
const MOVE: f64 = 0.15;
/// Effect rows kept per lesson.
const KEEP_ROWS: i64 = 30;
/// Retire cards across every project in 7 days.
pub(crate) const RETIRE_CARDS_PER_WEEK: i64 = 3;
/// A lesson asked about is not asked about again for this long, whatever the answer. After Keep, it is asked about
/// again only once the numbers its card showed have changed ([`kept_same`]).
const ASK_AGAIN_MS: i64 = 30 * DAY_MS;
/// Where a run counts for project rules and memory: started by a person (or a spec task, read from `spec_slug`).
pub(crate) const PERSON_ORIGINS: &[&str] = &["ws", "telegram", "watch"];

/// Runs in one window and how many of them went badly or were corrected.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Window {
    pub runs: i64,
    /// Rough or failed.
    pub bad: i64,
    pub corrections: i64,
}

impl Window {
    fn rate(&self) -> Option<f64> {
        (self.runs > 0).then(|| self.bad as f64 / self.runs as f64)
    }
    fn correction_rate(&self) -> Option<f64> {
        (self.runs > 0).then(|| self.corrections as f64 / self.runs as f64)
    }
}

/// What the comparison found for one lesson.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Effect {
    pub before: Window,
    pub after: Window,
    /// Every run in scope since adoption (for memory, read or not).
    pub runs_since: i64,
    /// Runs since adoption that used the lesson (rules: all of them).
    pub in_play: i64,
    /// Other lessons adopted in the same scope around it (see [`compute`]).
    pub confounded_with: i64,
    pub verdict: &'static str,
}

/// `too_early`, `unused`, `confounded`, `helped`, `hurt` or `no_effect`. `needs_play`: the lesson only acts when a
/// run reads it (memory), so never reading it is `unused`.
pub(crate) fn verdict(before: Window, after: Window, runs_since: i64, in_play: i64, needs_play: bool, confounded_with: i64) -> &'static str {
    if needs_play && runs_since >= UNUSED_AFTER && in_play == 0 {
        return "unused";
    }
    if after.runs < TOO_EARLY {
        return "too_early";
    }
    if confounded_with > 0 {
        return "confounded";
    }
    // A handful of runs before says nothing: two rough runs after three clean ones is not a lesson that hurts.
    if before.runs < TOO_EARLY {
        return "no_effect";
    }
    let (Some(rb), Some(ra), Some(cb), Some(ca)) = (before.rate(), after.rate(), before.correction_rate(), after.correction_rate()) else {
        return "no_effect";
    };
    // Both have to move the same way: fewer bad runs with more corrections is no evidence of anything.
    if ra - rb <= -MOVE && ca < cb {
        return "helped";
    }
    if ra - rb >= MOVE && ca > cb {
        return "hurt";
    }
    "no_effect"
}

fn pct(w: Window) -> String {
    w.rate().map(|r| format!("{}%", (r * 100.0).round() as i64)).unwrap_or_else(|| "–".into())
}

/// The line shown on the lesson, the same in PPM and on Telegram.
pub(crate) fn line(e: &Effect, adopted_at: i64, memory: bool) -> String {
    let since = jiff::Timestamp::from_millisecond(adopted_at)
        .map(|t| t.to_zoned(jiff::tz::TimeZone::system()).strftime("%b %-d").to_string())
        .unwrap_or_default();
    let runs = |n: i64| if n == 1 { "1 run".to_owned() } else { format!("{n} runs") };
    let head = format!("Since {since} · {}", runs(e.runs_since));
    let used = if memory { format!(" · used in {}", e.in_play) } else { String::new() };
    match e.verdict {
        "unused" => format!("{} · never used", runs(e.runs_since)),
        "too_early" => format!("{head}{used} · too early to tell"),
        "confounded" => {
            let n = e.confounded_with;
            format!("{head}{used} · confounded ({n} other lesson{} added around it)", if n == 1 { "" } else { "s" })
        }
        _ if e.before.runs == 0 => format!("{head}{used} · rough {} · no runs before to compare", pct(e.after)),
        _ if e.before.runs < TOO_EARLY => {
            format!("{head}{used} · rough {} · only {} before, too few to compare", pct(e.after), runs(e.before.runs))
        }
        v => {
            let word = match v {
                "helped" => "probably helped",
                "hurt" => "probably hurt",
                _ => "no observed effect",
            };
            format!(
                "{head}{used} · rough {} → {} · corrections {} → {} · {word}",
                pct(e.before),
                pct(e.after),
                e.before.corrections,
                e.after.corrections
            )
        }
    }
}

/// What `run_outcomes.in_force_json` records for one run: the adopted lessons that applied to it (`items`) and those
/// it used (`inPlay`: a rules lesson always, a memory only when the run read it through `memory_read` /
/// `memory_search`, a skill lesson only when the run loaded that skill). An agent's own rules apply only to that
/// agent's chat.
pub(crate) fn in_force_json(
    db: &Connection, session: &str, project: &str, memory_refs: &[String], skill_refs: &[String],
) -> rusqlite::Result<Option<String>> {
    let mut st = db.prepare(
        "SELECT id, target, coalesce(adopted_ref,''), coalesce(skill,''), coalesce(skill_path,'') FROM learn_items
         WHERE project=?1 AND status='adopted' AND (target<>'agent_rules' OR source_session=?2)",
    )?;
    let rows = st.query_map(params![project, session], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?))
    })?;
    let (mut in_force, mut in_play) = (Vec::new(), Vec::new());
    for row in rows {
        let (id, target, adopted_ref, skill, skill_path) = row?;
        let used = match target.as_str() {
            "memory" => memory_refs.iter().any(|m| *m == adopted_ref),
            "skill" => skill_refs.iter().any(|r| *r == skill || *r == skill_path || r.ends_with(&format!("/{skill}/SKILL.md"))),
            _ => true,
        };
        if used {
            in_play.push(id.clone());
        }
        in_force.push(id);
    }
    Ok((!in_force.is_empty()).then(|| json!({"items": in_force, "inPlay": in_play}).to_string()))
}

/// Whether a lesson counts only the runs that used it (a memory read, a skill loaded) rather than every run in scope.
fn used_only(item: &Value) -> bool {
    matches!(item["target"].as_str(), Some("memory" | "skill"))
}

/// The runs a lesson is judged on, as SQL over `run_outcomes o` with its parameters after `?1` (the lesson's id).
fn scope_sql(item: &Value) -> (String, Vec<String>) {
    let project = item["project"].as_str().unwrap_or("").to_owned();
    if item["target"] == "agent_rules" {
        ("o.project=?2 AND o.session_id=?3".into(), vec![project, item["sourceSession"].as_str().unwrap_or("").to_owned()])
    } else {
        let origins = PERSON_ORIGINS.iter().map(|o| format!("'{o}'")).collect::<Vec<_>>().join(",");
        (format!("o.project=?2 AND (o.origin IN ({origins}) OR o.spec_slug IS NOT NULL)"), vec![project])
    }
}

fn window(db: &Connection, item: &Value, filter: &str, order_limit: &str, at: &[i64]) -> rusqlite::Result<Window> {
    Ok(window_span(db, item, filter, order_limit, at)?.0)
}

/// A window and when its newest run ended (None when it is empty).
fn window_span(db: &Connection, item: &Value, filter: &str, order_limit: &str, at: &[i64]) -> rusqlite::Result<(Window, Option<i64>)> {
    let (scope, mut p) = scope_sql(item);
    p.insert(0, item["id"].as_str().unwrap_or("").to_owned());
    let n = p.len();
    let mut values: Vec<rusqlite::types::Value> = p.into_iter().map(rusqlite::types::Value::Text).collect();
    values.extend(at.iter().map(|v| rusqlite::types::Value::Integer(*v)));
    let filter = (0..at.len()).fold(filter.to_owned(), |f, i| f.replace(&format!("$T{i}"), &format!("?{}", n + i + 1)));
    db.query_row(
        &format!(
            "SELECT count(*), coalesce(sum(grade IN ('rough','failed')),0), coalesce(sum(corrected),0), max(ended_at) FROM (
               SELECT o.grade, o.corrected, o.ended_at FROM run_outcomes o
               WHERE {scope} AND o.grade<>'cancelled' AND ?1 IS NOT NULL AND {filter} {order_limit})"
        ),
        rusqlite::params_from_iter(values),
        |r| Ok((Window { runs: r.get(0)?, bad: r.get(1)?, corrections: r.get(2)? }, r.get(3)?)),
    )
}

const PLAYED: &str = "EXISTS(SELECT 1 FROM json_each(coalesce(o.in_force_json,'{}'),'$.inPlay') j WHERE j.value=?1)";

/// Compares one adopted lesson's runs before and after it.
pub(crate) fn compute(db: &Connection, item: &Value) -> rusqlite::Result<Effect> {
    let adopted = item["decidedAt"].as_i64().unwrap_or(0);
    // Memory and skill lessons are judged on the runs that used them; rules lessons on every run in scope.
    let memory = matches!(item["target"].as_str(), Some("memory" | "skill"));
    let last = format!("ORDER BY o.ended_at DESC LIMIT {WINDOW_RUNS}");
    let first = format!("ORDER BY o.ended_at ASC LIMIT {WINDOW_RUNS}");
    let before = window(db, item, "o.ended_at<$T0 AND o.ended_at>=$T1", &last, &[adopted, adopted - BEFORE_MS])?;
    let since = window(db, item, "o.ended_at>=$T0", "", &[adopted])?;
    let played = window(db, item, &format!("o.ended_at>=$T0 AND {PLAYED}"), "", &[adopted])?;
    let after_filter = if memory { format!("o.ended_at>=$T0 AND {PLAYED}") } else { "o.ended_at>=$T0".to_owned() };
    let (after, after_until) = window_span(db, item, &after_filter, &first, &[adopted])?;
    let in_play = if memory { played.runs } else { since.runs };
    // The same scope: an agent's own rules share runs only with that agent's other lessons; project rules and
    // memory share the project's runs. Another lesson adopted within 3 days of this one, or at any time up to the last
    // run the after window counts, acts on some of the runs after and none before.
    let confound_until = after_until.unwrap_or(adopted).max(adopted + CONFOUND_MS);
    let confounded_with: i64 = db.query_row(
        "SELECT count(*) FROM learn_items WHERE id<>?1 AND project=?2 AND status IN ('adopted','retired','superseded')
           AND decided_at IS NOT NULL AND decided_at>=?3-?4 AND decided_at<=?7
           AND (CASE WHEN ?5='agent_rules' THEN target='agent_rules' AND source_session=?6 ELSE target<>'agent_rules' END)",
        params![
            item["id"].as_str().unwrap_or(""),
            item["project"].as_str().unwrap_or(""),
            adopted,
            CONFOUND_MS,
            item["target"].as_str().unwrap_or(""),
            item["sourceSession"].as_str().unwrap_or(""),
            confound_until
        ],
        |r| r.get(0),
    )?;
    let verdict = verdict(before, after, since.runs, in_play, memory, confounded_with);
    Ok(Effect { before, after, runs_since: since.runs, in_play, confounded_with, verdict })
}

fn store(db: &Connection, item: &Value, e: &Effect, now: i64) -> rusqlite::Result<()> {
    let id = item["id"].as_str().unwrap_or("");
    let text = line(e, item["decidedAt"].as_i64().unwrap_or(0), used_only(item));
    db.execute(
        "INSERT INTO learn_effects(item_id,computed_at,runs_before,runs_after,rate_before,rate_after,corr_before,corr_after,
           in_play,verdict,runs_since,confounded_with,line) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
        params![
            id, now, e.before.runs, e.after.runs, e.before.rate(), e.after.rate(), e.before.corrections, e.after.corrections,
            e.in_play, e.verdict, e.runs_since, e.confounded_with, text
        ],
    )?;
    db.execute(
        "DELETE FROM learn_effects WHERE item_id=?1 AND id NOT IN (SELECT id FROM learn_effects WHERE item_id=?1 ORDER BY id DESC LIMIT ?2)",
        params![id, KEEP_ROWS],
    )?;
    Ok(())
}

/// The newest effect of a lesson, as the browser gets it; None before the first daily run.
pub(crate) fn latest(db: &Connection, item_id: &str) -> rusqlite::Result<Option<Value>> {
    db.query_row(
        "SELECT verdict, line, computed_at, runs_before, runs_after, rate_before, rate_after, corr_before, corr_after, in_play, runs_since
         FROM learn_effects WHERE item_id=?1 ORDER BY id DESC LIMIT 1",
        [item_id],
        |r| {
            Ok(json!({
                "verdict": r.get::<_, String>(0)?, "line": r.get::<_, String>(1)?, "computedAt": r.get::<_, i64>(2)?,
                "runsBefore": r.get::<_, i64>(3)?, "runsAfter": r.get::<_, i64>(4)?, "rateBefore": r.get::<_, Option<f64>>(5)?,
                "rateAfter": r.get::<_, Option<f64>>(6)?, "correctionsBefore": r.get::<_, i64>(7)?, "correctionsAfter": r.get::<_, i64>(8)?,
                "inPlay": r.get::<_, i64>(9)?, "runsSince": r.get::<_, i64>(10)?,
            }))
        },
    )
    .optional()
}

/// How full the place a lesson would be kept is (the caps: 12 learned rule lines per layer, 30 learned memories per
/// project), with what is in force there and each one's effect, so Save can ask which to retire when it is full.
pub(crate) fn room(db: &Connection, item: &Value, target: super::reflect::Target) -> rusqlite::Result<Value> {
    use super::reflect::Target;
    let project = item["project"].as_str().unwrap_or("");
    let session = item["sourceSession"].as_str().unwrap_or("");
    let (cap, what) = match target {
        Target::Memory => (items::CAP_MEMORIES, "memories"),
        Target::Skill => (items::CAP_SKILL_LESSONS, "lessons in this skill"),
        _ => (items::CAP_RULE_LINES, "rule lines"),
    };
    // A skill's room is its lessons file: the lessons added to that same skill (a patch takes no room).
    let same_place = |i: &Value| match target {
        Target::AgentRules => i["sourceSession"] == session,
        Target::Skill => i["skillPath"] == item["skillPath"] && i["patchOld"].is_null(),
        _ => true,
    };
    let mut in_force: Vec<Value> = items::list(db, Some(project), &["adopted"], 500)?
        .into_iter()
        .filter(|i| i["id"] != item["id"] && i["target"] == target.as_str() && same_place(i))
        .collect();
    attach(db, &mut in_force)?;
    let used = in_force.len() as i64;
    Ok(json!({"cap": cap, "what": what, "used": used, "full": used >= cap, "inForce": in_force}))
}

/// Puts each item's newest effect on it (`effect`, absent before the first run).
pub(crate) fn attach(db: &Connection, list: &mut [Value]) -> rusqlite::Result<()> {
    for item in list.iter_mut() {
        if let Some(e) = latest(db, item["id"].as_str().unwrap_or(""))? {
            item["effect"] = e;
        }
    }
    Ok(())
}

/// One lesson the job wants to ask about.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Candidate {
    pub item: Value,
    pub effect: Effect,
}

/// Whether this effect is worth a retire card: it seems to hurt, or it was never used in 40 runs.
fn wants_retire(e: &Effect) -> bool {
    e.verdict == "hurt" || (e.verdict == "unused" && e.runs_since >= RETIRE_UNUSED_AFTER)
}

/// Every adopted lesson's effect computed and stored; answers the lessons to ask about, within the week's cap, never a
/// locked one and never one asked about in the last 30 days. Hurting lessons first, then the oldest.
pub(crate) fn run(db: &Connection, now: i64) -> rusqlite::Result<(usize, Vec<Candidate>)> {
    db.execute("DELETE FROM learn_effects WHERE item_id NOT IN (SELECT id FROM learn_items)", [])?;
    let adopted = items::list(db, None, &["adopted"], 10_000)?;
    let mut wanted = Vec::new();
    for item in &adopted {
        let e = compute(db, item)?;
        store(db, item, &e, now)?;
        let id = item["id"].as_str().unwrap_or("");
        if wants_retire(&e) && item["locked"] != true && !asked_recently(db, id, now)? && !kept_same(db, id, &e)? {
            wanted.push(Candidate { item: item.clone(), effect: e });
        }
    }
    wanted.sort_by_key(|c| (c.effect.verdict != "hurt", c.item["decidedAt"].as_i64().unwrap_or(0)));
    let room = (RETIRE_CARDS_PER_WEEK - retire_cards_since(db, now - 7 * DAY_MS)?).max(0) as usize;
    wanted.truncate(room);
    Ok((adopted.len(), wanted))
}

const IS_RETIRE: &str = "kind='lesson' AND json_extract(payload_json,'$.retire') IS NOT NULL";

fn retire_cards_since(db: &Connection, since: i64) -> rusqlite::Result<i64> {
    db.query_row(&format!("SELECT count(*) FROM assistant_cards WHERE {IS_RETIRE} AND created_at>=?1"), [since], |r| r.get(0))
}

fn asked_recently(db: &Connection, item_id: &str, now: i64) -> rusqlite::Result<bool> {
    db.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM assistant_cards WHERE {IS_RETIRE} AND json_extract(payload_json,'$.learnItem')=?1 AND created_at>=?2)"),
        params![item_id, now - ASK_AGAIN_MS],
        |r| r.get(0),
    )
}

/// The numbers a retire card was raised on: both windows. With the after window fixed at the first 20 runs, they stop
/// changing once a lesson has those runs, so an unchanged basis means the person already answered this evidence.
fn basis(e: &Effect) -> Value {
    let w = |w: Window| json!([w.runs, w.bad, w.corrections]);
    json!({"before": w(e.before), "after": w(e.after)})
}

/// The lesson's last retire card was answered Keep on the same verdict and the same numbers: asking again would only
/// repeat it. New runs in a window that was not yet full, or another verdict, make it worth asking again.
fn kept_same(db: &Connection, item_id: &str, e: &Effect) -> rusqlite::Result<bool> {
    let last: Option<(Option<String>, String)> = db
        .query_row(
            &format!(
                "SELECT json_extract(answer_json,'$.note'), payload_json FROM assistant_cards
                 WHERE {IS_RETIRE} AND json_extract(payload_json,'$.learnItem')=?1 ORDER BY created_at DESC, rowid DESC LIMIT 1"
            ),
            [item_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((Some(note), payload)) = last else { return Ok(false) };
    let retire = serde_json::from_str::<Value>(&payload).unwrap_or_default()["retire"].take();
    Ok(note == "Kept" && retire["verdict"] == e.verdict && retire["basis"] == basis(e))
}

/// A retire card's payload: the lesson, and the verdict, line and numbers it was raised on.
pub(crate) fn retire_payload(item: &Value, e: &Effect) -> Value {
    let line = line(e, item["decidedAt"].as_i64().unwrap_or(0), used_only(item));
    json!({
        "learnItem": item["id"],
        "projectName": item["project"],
        "retire": {"verdict": e.verdict, "line": line, "lesson": item["lesson"], "target": item["target"], "basis": basis(e)},
    })
}

fn short(s: &str, n: usize) -> String {
    let mut out: String = s.chars().take(n).collect();
    if s.chars().count() > n {
        out.push('…');
    }
    out
}

/// The retire card's title and text: what the lesson is and what PPM saw since.
pub(crate) fn retire_text(item: &Value, e: &Effect) -> (&'static str, String) {
    let lesson = short(item["lesson"].as_str().unwrap_or(""), 120);
    if e.verdict == "unused" {
        ("This lesson is never used", format!("\"{lesson}\" · {} runs since, never read.", e.runs_since))
    } else {
        ("This lesson may not be helping", format!("\"{lesson}\" · {} runs since, rough {} → {}.", e.runs_since, pct(e.before), pct(e.after)))
    }
}

/// Stores and announces one retire card (kind `lesson` with `payload.retire`, so no new card kind is needed).
pub(crate) async fn raise_retire(s: &Server, c: &Candidate) {
    let (item, e) = (c.item.clone(), c.effect.clone());
    let project = item["project"].as_str().unwrap_or("").to_owned();
    let stored = api::db(s.clone(), move |db| {
        let (title, body) = retire_text(&item, &e);
        let project_key = api::project_path(db, item["project"].as_str().unwrap_or("")).ok();
        let payload = retire_payload(&item, &e);
        let card = card_store::insert(
            db,
            &card_store::NewCardRow {
                kind: "lesson",
                project_key: project_key.as_deref(),
                session_id: item["sourceSession"].as_str(),
                title,
                body: &body,
                payload: &payload,
                wake: "none",
                at: jiff::Timestamp::now().as_millisecond(),
            },
        )?;
        Ok(card_store::read(db, &card)?)
    })
    .await;
    match stored {
        Ok(Some(card)) => {
            card_store::announce(s, &card, card_store::is_waiting(&card), "created").await;
            super::announce(s, &project);
        }
        Ok(None) => {}
        Err(e) => log_warn!("learn", "retire card not stored: {}", e.1),
    }
}

/// Answers every open retire card of a lesson with what the person did (Remove, Keep, Lock), wherever they pressed.
pub(crate) async fn close_retire_cards(s: &Server, item_id: &str, note: &str, channel: &str) {
    let (id, note, channel) = (item_id.to_owned(), note.to_owned(), channel.to_owned());
    let moved = api::db(s.clone(), move |db| {
        let open: Vec<String> = db
            .prepare(&format!("SELECT id FROM assistant_cards WHERE {IS_RETIRE} AND status='open' AND json_extract(payload_json,'$.learnItem')=?1"))?
            .query_map([&id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let now = jiff::Timestamp::now().as_millisecond();
        let mut out = Vec::new();
        for card in open {
            let answer = json!({"by": "user", "channel": channel, "at": now, "note": note});
            out.push(card_store::cas(db, &card, "open", "answered", Some(&answer), now)?);
        }
        Ok(out)
    })
    .await;
    for m in moved.unwrap_or_default() {
        if let card_store::Moved { ok: true, card: Some(card), waiting_moved } = m {
            card_store::announce(s, &card, waiting_moved, "changed").await;
        }
    }
}

/// What a person did with a retire card, or with the same lesson in Learning: `remove` (through the undo paths:
/// the memory archived, the rules line taken out), `keep` (nothing changes) or `lock` (kept, never asked about again).
/// Every open retire card of the lesson is answered with it. Answers the toast and the lesson as it now stands.
pub(crate) async fn answer_retire(s: &Server, item: &str, action: &str, channel: &str) -> Result<(String, Value), api::Failure> {
    let (said, note, it) = match action {
        "remove" => ("Lesson removed.", "Removed", super::adopt::retire(s, item, "user").await?),
        "lock" => ("Locked: PPM will not ask about this lesson again.", "Locked", super::adopt::lock(s, item, true).await?),
        "keep" => {
            let id = item.to_owned();
            let it = api::db(s.clone(), move |db| items::get(db, &id)?.ok_or_else(|| api::Failure(axum::http::StatusCode::NOT_FOUND, "No such lesson".into())))
                .await?;
            if it["status"] != "adopted" {
                return Err(api::Failure(axum::http::StatusCode::CONFLICT, "This lesson is not in force any more".into()));
            }
            ("Kept.", "Kept", it)
        }
        _ => return Err(api::bad("action must be remove, keep or lock")),
    };
    close_retire_cards(s, item, note, channel).await;
    super::announce(s, it["project"].as_str().unwrap_or(""));
    Ok((said.to_owned(), it))
}

static RUN_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The daily job: effects for every lesson, then the retire cards, when `effects` is on. Answers how many lessons
/// were measured and how many cards went out.
pub(crate) async fn run_now(s: &Server) -> Result<(usize, usize), api::Failure> {
    // One job at a time: the cards it picks are counted against those already stored, so the daily run and a
    // Measure now (or two presses) running together would each see room for three and raise the same lesson twice.
    let _one = RUN_LOCK.lock().await;
    let now = jiff::Timestamp::now().as_millisecond();
    let (measured, wanted, on, projects) = api::db(s.clone(), move |db| {
        let on = super::settings::read(db).effects;
        let (n, wanted) = run(db, now)?;
        let projects: Vec<String> = db
            .prepare("SELECT DISTINCT project FROM learn_items WHERE status='adopted'")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok((n, wanted, on, projects))
    })
    .await?;
    let cards = if on { wanted.len() } else { 0 };
    if on {
        for c in &wanted {
            raise_retire(s, c).await;
        }
    }
    for p in &projects {
        super::announce(s, p);
    }
    Ok((measured, cards))
}

const HOUR_MS: i64 = 60 * 60 * 1000;

/// What the job's schedule is read from (ppm/196): the newest effect row, when the job last ran (kept in
/// `learn_state.effectsRanAt` after every attempt, since a run that measures nothing leaves no row), whether that
/// attempt failed, and when PPM first kept a ledger (the start of the clock on a new database).
#[derive(Debug, PartialEq)]
pub(crate) struct EffectsAnchor {
    pub last_row: Option<i64>,
    pub ran_at: Option<i64>,
    pub failed: bool,
    pub tracked_since: i64,
}

/// Reads the schedule's anchor (ppm/196).
pub(crate) fn effects_anchor(db: &Connection, now: i64) -> rusqlite::Result<EffectsAnchor> {
    let last_row = db.query_row("SELECT max(computed_at) FROM learn_effects", [], |r| r.get::<_, Option<i64>>(0))?;
    let tracked_since = super::ledger::tracked_since(db, now)?;
    let state = crate::basic::settings_store::get(db, "learn_state")?.filter(Value::is_object).unwrap_or_else(|| json!({}));
    Ok(EffectsAnchor { last_row, ran_at: state["effectsRanAt"].as_i64(), failed: state["effectsFailed"] == true, tracked_since })
}

/// Stamps an attempt of the job, whether it worked or not. Read, change and write in one go, so the other keys of
/// `learn_state` (`trackedSince`, `build`) stay.
pub(crate) fn stamp_effects_run(db: &Connection, now: i64, failed: bool) -> rusqlite::Result<()> {
    let mut state = crate::basic::settings_store::get(db, "learn_state")?.filter(Value::is_object).unwrap_or_else(|| json!({}));
    state["effectsRanAt"] = json!(now);
    state["effectsFailed"] = json!(failed);
    crate::basic::settings_store::put(db, "learn_state", &state)
}

/// Never sooner than this, so a start-up or a stamp that did not stick cannot make the job loop.
const MIN_DELAY_MS: i64 = 5 * 60 * 1000;

/// How long until the job runs again: a day after its last attempt (an hour after a failed one), counted from the
/// newest of its last effect row and its stamp, or from when PPM began keeping a ledger when it never ran. A run that
/// measures nothing leaves no row, so without the stamp this was "5 minutes" for ever.
pub(crate) fn next_effects_delay_ms(last_row: Option<i64>, ran_at: Option<i64>, failed: bool, tracked_since: i64, now: i64) -> i64 {
    let anchor = last_row.into_iter().chain(ran_at).max().unwrap_or(tracked_since);
    (anchor + if failed { HOUR_MS } else { DAY_MS } - now).max(MIN_DELAY_MS)
}

/// Runs the job once a day (an hour after a failed attempt), the first run a day after PPM began keeping a ledger on
/// a new database. The day's card is not this loop's business: `daily::start` keeps it.
pub(crate) fn start(s: Server) {
    tokio::spawn(async move {
        loop {
            let now = jiff::Timestamp::now().as_millisecond();
            let wait = match api::db(s.clone(), move |db| Ok(effects_anchor(db, now)?)).await {
                Ok(a) => next_effects_delay_ms(a.last_row, a.ran_at, a.failed, a.tracked_since, now),
                Err(e) => {
                    log_warn!("learn", "effects schedule unreadable: {}", e.1);
                    HOUR_MS
                }
            };
            tokio::time::sleep(std::time::Duration::from_millis(wait as u64)).await;
            let failed = match run_now(&s).await {
                Ok((n, cards)) => {
                    log_info!("learn", "effects: {n} lessons measured, {cards} retire cards");
                    false
                }
                Err(e) => {
                    log_warn!("learn", "effects job failed: {}", e.1);
                    true
                }
            };
            let at = jiff::Timestamp::now().as_millisecond();
            if let Err(e) = api::db(s.clone(), move |db| Ok(stamp_effects_run(db, at, failed)?)).await {
                log_warn!("learn", "effects run not stamped: {}", e.1);
                tokio::time::sleep(std::time::Duration::from_millis(MIN_DELAY_MS as u64)).await;
            }
            // Phase D5: lessons unused for 30 days, archived only with auto-archive on and never on the first pass
            // after an update.
            match super::ledger::archive_pass(&s).await {
                Ok(0) => {}
                Ok(n) => log_info!("learn", "auto-archive: {n} unused lessons archived (Undo in Learning → Changes)"),
                Err(e) => log_warn!("learn", "archive pass failed: {}", e.1),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(runs: i64, bad: i64, corrections: i64) -> Window {
        Window { runs, bad, corrections }
    }

    /// ppm/196 (b): with no effect row (nothing adopted yet) the job used to come back every 5 minutes for ever.
    #[test]
    fn the_job_waits_a_day_after_a_run_that_measured_nothing() {
        let now = 10 * DAY_MS;
        let min = 60_000;
        // Ran a minute ago, left no row: a day from that run, not 5 minutes.
        assert_eq!(next_effects_delay_ms(None, Some(now - min), false, 0, now), DAY_MS - min);
        // A new database: nothing ran, nothing was measured, the clock starts when PPM began keeping a ledger.
        assert_eq!(next_effects_delay_ms(None, None, false, now, now), DAY_MS);
        assert_eq!(next_effects_delay_ms(None, None, false, now - 3 * HOUR_MS, now), DAY_MS - 3 * HOUR_MS);
        // The newest of the row and the stamp wins.
        assert_eq!(next_effects_delay_ms(Some(now - 2 * HOUR_MS), Some(now - HOUR_MS), false, 0, now), DAY_MS - HOUR_MS);
        assert_eq!(next_effects_delay_ms(Some(now - HOUR_MS), Some(now - 5 * HOUR_MS), false, 0, now), DAY_MS - HOUR_MS);
        // A failed attempt is tried again in an hour, not in 5 minutes and not in a day.
        assert_eq!(next_effects_delay_ms(None, Some(now - 10 * min), true, 0, now), HOUR_MS - 10 * min);
        assert_eq!(next_effects_delay_ms(Some(now - 2 * DAY_MS), Some(now - 10 * min), true, 0, now), HOUR_MS - 10 * min);
        // Overdue: soon, but never sooner than 5 minutes (a start-up, or a failed stamp, must not make a busy loop).
        assert_eq!(next_effects_delay_ms(Some(0), None, false, 0, now), 5 * min);
        assert_eq!(next_effects_delay_ms(None, Some(now - 2 * DAY_MS), true, 0, now), 5 * min);
    }

    /// The stamp survives a restart, is written together with the rest of `learn_state`, and does not cost it a key.
    #[test]
    fn a_run_is_stamped_without_losing_the_rest_of_the_learn_state() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::storage::open(tmp.path()).unwrap();
        crate::basic::settings_store::put(&db, "learn_state", &json!({"trackedSince": 5, "build": "b1"})).unwrap();
        let a = effects_anchor(&db, 100).unwrap();
        assert_eq!(a, EffectsAnchor { last_row: None, ran_at: None, failed: false, tracked_since: 5 });
        stamp_effects_run(&db, 1_000, true).unwrap();
        let a = effects_anchor(&db, 2_000).unwrap();
        assert_eq!((a.ran_at, a.failed, a.tracked_since), (Some(1_000), true, 5));
        stamp_effects_run(&db, 3_000, false).unwrap();
        let a = effects_anchor(&db, 4_000).unwrap();
        assert_eq!((a.ran_at, a.failed), (Some(3_000), false));
        let state = crate::basic::settings_store::get(&db, "learn_state").unwrap().unwrap();
        assert_eq!((state["trackedSince"].as_i64(), state["build"].as_str()), (Some(5), Some("b1")));
        // A database with no `learn_state` at all: the stamp makes one, and tracked_since starts at `now`.
        let tmp2 = tempfile::tempdir().unwrap();
        let fresh = crate::storage::open(tmp2.path()).unwrap();
        stamp_effects_run(&fresh, 50, false).unwrap();
        assert_eq!(effects_anchor(&fresh, 60).unwrap().ran_at, Some(50));
    }

    /// The verdict table on synthetic counts.
    #[test]
    fn the_verdict_table() {
        // (before, after, runs since, in play, needs play, confounded) → verdict
        let cases: &[(Window, Window, i64, i64, bool, i64, &str)] = &[
            (w(20, 6, 6), w(9, 0, 0), 9, 9, false, 0, "too_early"),
            (w(20, 6, 6), w(20, 2, 1), 23, 23, false, 0, "helped"),
            (w(20, 2, 1), w(20, 6, 5), 30, 30, false, 0, "hurt"),
            (w(20, 6, 6), w(20, 2, 8), 23, 23, false, 0, "no_effect"),
            (w(20, 4, 2), w(20, 3, 1), 23, 23, false, 0, "no_effect"),
            (w(20, 6, 6), w(20, 2, 1), 23, 23, false, 1, "confounded"),
            (w(20, 6, 6), w(0, 0, 0), 40, 0, true, 0, "unused"),
            (w(20, 6, 6), w(0, 0, 0), 19, 0, true, 0, "too_early"),
            (w(20, 6, 6), w(0, 0, 0), 40, 0, true, 2, "unused"),
            (w(0, 0, 0), w(20, 2, 1), 20, 20, false, 0, "no_effect"),
            // Too few runs before: 3 clean, then 2 rough and 1 corrected in 10 is no evidence of harm.
            (w(3, 0, 0), w(10, 2, 1), 10, 10, false, 0, "no_effect"),
            (w(9, 0, 0), w(20, 8, 6), 20, 20, false, 0, "no_effect"),
            (w(10, 0, 0), w(20, 8, 6), 20, 20, false, 0, "hurt"),
            (w(20, 6, 6), w(12, 1, 0), 30, 12, true, 0, "helped"),
        ];
        for (b, a, since, play, needs, conf, want) in cases {
            assert_eq!(verdict(*b, *a, *since, *play, *needs, *conf), *want, "{b:?} {a:?} {since} {play} {needs} {conf}");
        }
    }

    #[test]
    fn the_line_never_says_helped_without_probably() {
        let e = |v: &'static str, b: Window, a: Window, since: i64| Effect { before: b, after: a, runs_since: since, in_play: since, confounded_with: 1, verdict: v };
        let at = jiff::Timestamp::now().as_millisecond();
        let helped = line(&e("helped", w(16, 5, 6), w(17, 2, 1), 23), at, false);
        assert!(helped.ends_with("rough 31% → 12% · corrections 6 → 1 · probably helped"), "{helped}");
        assert!(helped.starts_with("Since ") && helped.contains(" · 23 runs · "), "{helped}");
        assert_eq!(line(&e("unused", w(0, 0, 0), w(0, 0, 0), 40), at, true), "40 runs · never used");
        assert!(line(&e("confounded", w(1, 0, 0), w(12, 0, 0), 12), at, false).ends_with("confounded (1 other lesson added around it)"));
        let two = Effect { confounded_with: 2, ..e("confounded", w(1, 0, 0), w(12, 0, 0), 12) };
        assert!(line(&two, at, false).ends_with("confounded (2 other lessons added around it)"));
        assert!(line(&e("hurt", w(20, 2, 1), w(20, 6, 5), 30), at, false).ends_with("probably hurt"));
        assert!(line(&e("no_effect", w(0, 0, 0), w(20, 2, 1), 20), at, false).ends_with("no runs before to compare"));
        assert!(line(&e("no_effect", w(3, 0, 0), w(10, 2, 1), 10), at, false).ends_with("rough 20% · only 3 runs before, too few to compare"));
        assert!(line(&e("too_early", w(5, 1, 1), w(3, 0, 0), 3), at, true).contains("used in 3 · too early to tell"));
    }

    fn seed() -> (tempfile::TempDir, crate::storage::Db) {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::storage::open(tmp.path()).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('alpha','/tmp/alpha',0)", []).unwrap();
        (tmp, db)
    }

    fn adopt(db: &Connection, target: super::super::reflect::Target, scope: &str, decided: i64, adopted_ref: Option<&str>) -> String {
        let lesson = super::super::reflect::Lesson {
            cue: format!("cue {decided} {scope} {}", target.as_str()), lesson: "Take the lock.".into(), evidence: "t".into(), confidence: "high".into(), target,
        };
        let kind = if target == super::super::reflect::Target::AgentRules { "agent" } else { "project" };
        let id = items::insert(db, &items::NewItem {
            project: "alpha", scope_kind: kind, scope_id: scope, lesson: &lesson, status: "adopted", lint: &[],
            source_session: if kind == "agent" { scope } else { "chat-1" }, source_turns: &[], cost_usd: None, now: decided,
        }).unwrap();
        db.execute("UPDATE learn_items SET decided_at=?2, adopted_ref=?3 WHERE id=?1", params![id, decided, adopted_ref]).unwrap();
        id
    }

    /// `n` runs of `session`, ending from `from` one minute apart; `bad` of them rough, `corrected` of those corrected.
    fn runs(db: &Connection, session: &str, origin: &str, from: i64, n: i64, bad: i64, corrected: i64, in_force: Option<&str>) {
        for i in 0..n {
            let grade = if i < bad { "rough" } else { "clean" };
            db.execute(
                "INSERT INTO run_outcomes(session_id,project,provider_id,turn_id,origin,started_at,ended_at,grade,end_kind,corrected,in_force_json)
                 VALUES(?1,'alpha','claude','t',?2,?3,?3,?4,'done',?5,?6)",
                params![session, origin, from + i * 60_000, grade, i < corrected, in_force],
            )
            .unwrap();
        }
    }

    #[test]
    fn a_rules_lesson_is_judged_on_the_projects_person_runs_and_asked_about_when_it_hurts() {
        let (_tmp, db) = seed();
        let now = jiff::Timestamp::now().as_millisecond();
        let adopted = now - 10 * DAY_MS;
        let id = adopt(&db, super::super::reflect::Target::ProjectRules, "alpha", adopted, None);
        runs(&db, "chat-1", "ws", adopted - 2 * DAY_MS, 20, 2, 1, None);
        runs(&db, "chat-1", "ws", adopted + DAY_MS, 20, 7, 6, None);
        // A schedule's runs are not the person's and do not count.
        runs(&db, "chat-1", "schedule", adopted + DAY_MS, 30, 30, 0, None);
        let item = items::get(&db, &id).unwrap().unwrap();
        let e = compute(&db, &item).unwrap();
        assert_eq!((e.before, e.after, e.runs_since, e.verdict), (w(20, 2, 1), w(20, 7, 6), 20, "hurt"));
        let (measured, wanted) = run(&db, now).unwrap();
        assert_eq!((measured, wanted.len()), (1, 1));
        let stored = latest(&db, &id).unwrap().unwrap();
        assert_eq!(stored["verdict"], "hurt");
        assert!(stored["line"].as_str().unwrap().ends_with("rough 10% → 35% · corrections 1 → 6 · probably hurt"), "{stored}");
        // Locked: never asked about.
        db.execute("UPDATE learn_items SET locked=1 WHERE id=?1", [&id]).unwrap();
        assert!(run(&db, now).unwrap().1.is_empty());
        let rows: i64 = db.query_row("SELECT count(*) FROM learn_effects WHERE item_id=?1", [&id], |r| r.get(0)).unwrap();
        assert_eq!(rows, 2, "one row per run");
    }

    #[test]
    fn a_memory_never_read_is_unused_and_one_read_is_judged_on_the_runs_that_read_it() {
        let (_tmp, db) = seed();
        let now = jiff::Timestamp::now().as_millisecond();
        let adopted = now - 10 * DAY_MS;
        let unread = adopt(&db, super::super::reflect::Target::Memory, "alpha", adopted, Some("m-aaaaaaaa"));
        runs(&db, "chat-1", "ws", adopted - DAY_MS, 10, 5, 5, None);
        runs(&db, "chat-1", "ws", adopted + 5 * DAY_MS, 41, 0, 0, Some(r#"{"items":["x"],"inPlay":[]}"#));
        let e = compute(&db, &items::get(&db, &unread).unwrap().unwrap()).unwrap();
        assert_eq!((e.verdict, e.runs_since, e.in_play), ("unused", 41, 0));
        let wanted = run(&db, now).unwrap().1;
        assert_eq!(wanted.len(), 1, "unused after 40 runs: asked about");
        assert_eq!(retire_text(&wanted[0].item, &wanted[0].effect).0, "This lesson is never used");

        let (_tmp2, db) = seed();
        let read = adopt(&db, super::super::reflect::Target::Memory, "alpha", adopted, Some("m-bbbbbbbb"));
        let played = format!(r#"{{"items":["{read}"],"inPlay":["{read}"]}}"#);
        runs(&db, "chat-1", "ws", adopted - DAY_MS, 10, 5, 5, None);
        runs(&db, "chat-1", "ws", adopted + DAY_MS, 12, 0, 0, Some(&played));
        runs(&db, "chat-1", "ws", adopted + 3 * DAY_MS, 30, 30, 30, Some(r#"{"items":[],"inPlay":[]}"#));
        let e = compute(&db, &items::get(&db, &read).unwrap().unwrap()).unwrap();
        assert_eq!((e.after, e.in_play, e.runs_since, e.verdict), (w(12, 0, 0), 12, 42, "helped"), "runs that did not read it say nothing about it");
    }

    #[test]
    fn two_lessons_adopted_within_three_days_are_confounded_but_another_agents_are_not() {
        let (_tmp, db) = seed();
        let now = jiff::Timestamp::now().as_millisecond();
        let adopted = now - 10 * DAY_MS;
        let a = adopt(&db, super::super::reflect::Target::AgentRules, "agent-1", adopted, None);
        adopt(&db, super::super::reflect::Target::AgentRules, "agent-2", adopted + DAY_MS, None);
        runs(&db, "agent-1", "schedule", adopted - DAY_MS, 20, 10, 10, None);
        runs(&db, "agent-1", "schedule", adopted + DAY_MS, 20, 0, 0, None);
        runs(&db, "chat-9", "ws", adopted + DAY_MS, 20, 20, 20, None);
        let e = compute(&db, &items::get(&db, &a).unwrap().unwrap()).unwrap();
        assert_eq!((e.before, e.after, e.verdict), (w(20, 10, 10), w(20, 0, 0), "helped"), "an agent's own rules count every run of that agent");
        let mem = adopt(&db, super::super::reflect::Target::Memory, "alpha", adopted + 2 * DAY_MS, None);
        let rules = adopt(&db, super::super::reflect::Target::ProjectRules, "alpha", adopted, None);
        let e = compute(&db, &items::get(&db, &rules).unwrap().unwrap()).unwrap();
        assert_eq!((e.confounded_with, e.verdict), (1, "confounded"), "memory and project rules share the project's runs");
        let _ = mem;
    }

    #[test]
    fn a_lesson_adopted_before_the_after_window_ends_confounds_and_one_after_it_does_not() {
        let now = jiff::Timestamp::now().as_millisecond();
        let adopted = now - 20 * DAY_MS;
        // The agent's first 20 runs after adoption come 8 days on, a minute apart; a second lesson of its own adopted
        // at `other` (days after adoption, as minutes) confounds only while it is in force for some of them.
        let verdict = |other: Option<i64>, more_runs: bool| {
            let (_tmp, db) = seed();
            let a = adopt(&db, super::super::reflect::Target::AgentRules, "agent-1", adopted, None);
            runs(&db, "agent-1", "ws", adopted - DAY_MS, 20, 10, 10, None);
            runs(&db, "agent-1", "ws", adopted + 8 * DAY_MS, 20, 0, 0, None);
            if more_runs {
                runs(&db, "agent-1", "ws", adopted + 12 * DAY_MS, 30, 30, 30, None);
            }
            if let Some(at) = other {
                adopt(&db, super::super::reflect::Target::AgentRules, "agent-1", adopted + at, None);
            }
            compute(&db, &items::get(&db, &a).unwrap().unwrap()).unwrap().verdict
        };
        assert_eq!(verdict(None, false), "helped");
        assert_eq!(verdict(Some(6 * DAY_MS), false), "confounded", "adopted before the after window");
        assert_eq!(verdict(Some(8 * DAY_MS + 10 * 60_000), false), "confounded", "adopted in the middle of it");
        assert_eq!(verdict(Some(9 * DAY_MS), false), "helped", "adopted after its last run");
        // The after window is the first 20 runs: later runs and later lessons do not change the verdict.
        assert_eq!(verdict(Some(11 * DAY_MS), true), "helped");
    }

    #[test]
    fn at_most_three_retire_cards_a_week_and_never_twice_a_month_for_one_lesson() {
        let (_tmp, db) = seed();
        let now = jiff::Timestamp::now().as_millisecond();
        for i in 0..5 {
            let at = now - (40 + i * 5) * DAY_MS;
            let id = adopt(&db, super::super::reflect::Target::AgentRules, &format!("agent-{i}"), at, None);
            runs(&db, &format!("agent-{i}"), "ws", at - DAY_MS, 20, 0, 0, None);
            runs(&db, &format!("agent-{i}"), "ws", at + DAY_MS, 20, 10, 10, None);
            let _ = id;
        }
        let wanted = run(&db, now).unwrap().1;
        assert_eq!(wanted.len(), 3);
        for c in &wanted {
            let payload = json!({"learnItem": c.item["id"], "retire": {"verdict": "hurt"}});
            card_store::insert(&db, &card_store::NewCardRow {
                kind: "lesson", project_key: None, session_id: None, title: "t", body: "b", payload: &payload, wake: "none", at: now,
            }).unwrap();
        }
        assert!(run(&db, now).unwrap().1.is_empty(), "the week's three are spent");
        let later = run(&db, now + 8 * DAY_MS).unwrap().1;
        assert_eq!(later.len(), 2, "a week on: only the two never asked about");
    }

    #[test]
    fn keep_holds_until_the_numbers_the_card_showed_change() {
        let (_tmp, db) = seed();
        let now = jiff::Timestamp::now().as_millisecond();
        let at = now - 100 * DAY_MS;
        adopt(&db, super::super::reflect::Target::AgentRules, "agent-1", at, None);
        runs(&db, "agent-1", "ws", at - DAY_MS, 20, 0, 0, None);
        // 12 of the 20 runs the after window will count: hurt already, not settled yet.
        runs(&db, "agent-1", "ws", at + DAY_MS, 12, 8, 8, None);
        let ask = |when: i64, note: &str| {
            let c = run(&db, when).unwrap().1.pop().expect("a retire card is due");
            let card = card_store::insert(&db, &card_store::NewCardRow {
                kind: "lesson", project_key: None, session_id: None, title: "t", body: "b", payload: &retire_payload(&c.item, &c.effect), wake: "none", at: when,
            }).unwrap();
            db.execute("UPDATE assistant_cards SET status='answered', answer_json=?2 WHERE id=?1", params![card, json!({"by": "user", "note": note}).to_string()]).unwrap();
        };
        ask(now, "Kept");
        assert!(run(&db, now + 31 * DAY_MS).unwrap().1.is_empty(), "the same numbers, already answered Keep");
        // The window fills: new evidence, so it is worth asking again.
        runs(&db, "agent-1", "ws", at + 2 * DAY_MS, 8, 8, 8, None);
        ask(now + 31 * DAY_MS, "Kept");
        // Now the first 20 runs are in and the numbers never move again: Keep on them holds like Lock.
        runs(&db, "agent-1", "ws", at + 3 * DAY_MS, 20, 20, 20, None);
        assert!(run(&db, now + 400 * DAY_MS).unwrap().1.is_empty(), "a settled verdict answered Keep is not asked again");
        // An answer other than Keep (a card that was only dismissed, say) does not hold it back.
        db.execute("UPDATE assistant_cards SET answer_json=json_set(answer_json,'$.note','Dismissed')", []).unwrap();
        assert_eq!(run(&db, now + 400 * DAY_MS).unwrap().1.len(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn two_runs_at_once_raise_three_cards_once_each() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        let db = crate::storage::open(tmp.path()).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('alpha','/tmp/alpha',0)", []).unwrap();
        crate::basic::settings_store::put(&db, "learn", &json!({"effects": true})).unwrap();
        let now = jiff::Timestamp::now().as_millisecond();
        for i in 0..5 {
            let at = now - (40 + i * 5) * DAY_MS;
            adopt(&db, super::super::reflect::Target::AgentRules, &format!("agent-{i}"), at, None);
            runs(&db, &format!("agent-{i}"), "ws", at - DAY_MS, 20, 0, 0, None);
            runs(&db, &format!("agent-{i}"), "ws", at + DAY_MS, 20, 10, 10, None);
        }
        // The daily job and a Measure now (or two presses) at the same moment.
        let (a, b) = tokio::join!(run_now(&s), run_now(&s));
        assert_eq!(a.unwrap().1 + b.unwrap().1, 3, "three cards between them");
        let per_lesson: Vec<i64> = db
            .prepare(&format!("SELECT count(*) FROM assistant_cards WHERE {IS_RETIRE} GROUP BY json_extract(payload_json,'$.learnItem')"))
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(per_lesson, vec![1, 1, 1], "never two cards for one lesson");
    }

    #[test]
    fn in_force_records_what_applied_and_what_was_used() {
        let (_tmp, db) = seed();
        let rules = adopt(&db, super::super::reflect::Target::ProjectRules, "alpha", 1, None);
        let own = adopt(&db, super::super::reflect::Target::AgentRules, "agent-1", 1, None);
        let other = adopt(&db, super::super::reflect::Target::AgentRules, "agent-2", 1, None);
        let mem = adopt(&db, super::super::reflect::Target::Memory, "alpha", 1, Some("m-12345678"));
        let read: Value = serde_json::from_str(&in_force_json(&db, "agent-1", "alpha", &["m-12345678".into()], &[]).unwrap().unwrap()).unwrap();
        let ids = |v: &Value| v.as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_owned()).collect::<std::collections::BTreeSet<_>>();
        assert_eq!(ids(&read["items"]), [&rules, &own, &mem].into_iter().cloned().collect());
        assert!(!ids(&read["items"]).contains(&other), "another agent's own rules do not apply");
        assert_eq!(ids(&read["inPlay"]), [&rules, &own, &mem].into_iter().cloned().collect());
        let unread: Value = serde_json::from_str(&in_force_json(&db, "agent-1", "alpha", &[], &[]).unwrap().unwrap()).unwrap();
        assert!(!ids(&unread["inPlay"]).contains(&mem));
        assert_eq!(in_force_json(&db, "x", "beta", &[], &[]).unwrap(), None, "nothing in force: no column value");
        // Phase D: a skill lesson is in play only in a run that loaded its skill, by name or by its SKILL.md.
        let skill = adopt(&db, super::super::reflect::Target::Skill, "alpha", 1, None);
        items::set_skill(&db, &skill, "deploy", "/p/alpha/.claude/skills/deploy/SKILL.md", None).unwrap();
        for (refs, played) in [(vec!["deploy"], true), (vec!["/p/alpha/.claude/skills/deploy/SKILL.md"], true), (vec!["release"], false), (vec![], false)] {
            let refs: Vec<String> = refs.into_iter().map(str::to_owned).collect();
            let v: Value = serde_json::from_str(&in_force_json(&db, "agent-1", "alpha", &[], &refs).unwrap().unwrap()).unwrap();
            assert!(ids(&v["items"]).contains(&skill));
            assert_eq!(ids(&v["inPlay"]).contains(&skill), played, "{refs:?}");
        }
    }
}
