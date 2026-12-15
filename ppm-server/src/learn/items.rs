//! What PPM learned and what learning spent (ppm/154 phase B): `learn_items` rows from proposal to adoption or
//! rejection, the day's spend and call count, the per-project back-off and the per-chat review clock.

use super::reflect::{cue_hash, Lesson, Target};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

/// At most this many reviews a day, whatever they cost.
pub(crate) const MAX_REVIEWS_PER_DAY: i64 = 30;
/// One review per chat in this long.
pub(crate) const REVIEW_EVERY_MS: i64 = 6 * 60 * 60 * 1000;
/// After this many answers in a row that taught nothing, only every 3rd trigger runs.
const BACKOFF_AFTER: i64 = 10;
const BACKOFF_EVERY: i64 = 3;
/// Rejected and blocked rows lose their text after this long and keep only `cue_hash`.
const FORGET_TEXT_MS: i64 = 90 * 24 * 60 * 60 * 1000;
/// Retired rows are kept this long.
const KEEP_RETIRED_MS: i64 = 365 * 24 * 60 * 60 * 1000;

pub(crate) struct NewItem<'a> {
    pub project: &'a str,
    pub scope_kind: &'a str,
    pub scope_id: &'a str,
    pub lesson: &'a Lesson,
    pub status: &'a str,
    pub lint: &'a [Value],
    pub source_session: &'a str,
    pub source_turns: &'a [String],
    pub cost_usd: Option<f64>,
    pub now: i64,
}

pub(crate) fn insert(db: &Connection, n: &NewItem<'_>) -> rusqlite::Result<String> {
    let id = format!("li-{}", uuid::Uuid::new_v4().simple());
    db.execute(
        "INSERT INTO learn_items(id,project,scope_kind,scope_id,target,cue,cue_hash,lesson,evidence,confidence,status,lint_json,
           source_session,source_turns_json,created_at,cost_usd)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
        params![
            id, n.project, n.scope_kind, n.scope_id, n.lesson.target.as_str(), n.lesson.cue, cue_hash(&n.lesson.cue), n.lesson.lesson,
            n.lesson.evidence, n.lesson.confidence, n.status, if n.lint.is_empty() { None } else { Some(json!(n.lint).to_string()) },
            n.source_session, json!(n.source_turns).to_string(), n.now, n.cost_usd
        ],
    )?;
    Ok(id)
}

const COLUMNS: &str = "id,project,scope_kind,scope_id,target,target_ref,cue,lesson,evidence,confidence,status,lint_json,card_id,
  base_revision,adopted_ref,locked,source_session,source_turns_json,created_at,decided_at,retired_at,retire_reason,cost_usd,
  replaces_item,(SELECT r.lesson FROM learn_items r WHERE r.id=learn_items.replaces_item),skill,skill_path,patch_old";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let json_col = |i: usize| -> rusqlite::Result<Value> {
        Ok(r.get::<_, Option<String>>(i)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null))
    };
    Ok(json!({
        "id": r.get::<_, String>(0)?, "project": r.get::<_, String>(1)?, "scopeKind": r.get::<_, String>(2)?,
        "scopeId": r.get::<_, String>(3)?, "target": r.get::<_, String>(4)?, "targetRef": r.get::<_, Option<String>>(5)?,
        "cue": r.get::<_, Option<String>>(6)?, "lesson": r.get::<_, Option<String>>(7)?, "evidence": r.get::<_, Option<String>>(8)?,
        "confidence": r.get::<_, Option<String>>(9)?, "status": r.get::<_, String>(10)?, "lint": json_col(11)?,
        "cardId": r.get::<_, Option<String>>(12)?, "baseRevision": r.get::<_, Option<String>>(13)?,
        "adoptedRef": r.get::<_, Option<String>>(14)?, "locked": r.get::<_, bool>(15)?, "sourceSession": r.get::<_, Option<String>>(16)?,
        "sourceTurns": json_col(17)?, "createdAt": r.get::<_, i64>(18)?, "decidedAt": r.get::<_, Option<i64>>(19)?,
        "retiredAt": r.get::<_, Option<i64>>(20)?, "retireReason": r.get::<_, Option<String>>(21)?, "costUsd": r.get::<_, Option<f64>>(22)?,
        "replaces": r.get::<_, Option<String>>(23)?, "replacesLesson": r.get::<_, Option<String>>(24)?,
        "skill": r.get::<_, Option<String>>(25)?, "skillPath": r.get::<_, Option<String>>(26)?, "patchOld": r.get::<_, Option<String>>(27)?,
    }))
}

pub(crate) fn get(db: &Connection, id: &str) -> rusqlite::Result<Option<Value>> {
    db.query_row(&format!("SELECT {COLUMNS} FROM learn_items WHERE id=?1"), [id], row).optional()
}

/// A project's items (or every project's) in the given statuses (none given: every status), newest first.
pub(crate) fn list(db: &Connection, project: Option<&str>, statuses: &[&str], limit: i64) -> rusqlite::Result<Vec<Value>> {
    // `IN ()` is valid SQLite and matches nothing, so no statuses must mean no status condition at all.
    let by_status = if statuses.is_empty() {
        "1".to_owned()
    } else {
        format!("status IN ({})", statuses.iter().map(|_| "?").collect::<Vec<_>>().join(","))
    };
    let sql = format!(
        "SELECT {COLUMNS} FROM learn_items WHERE {by_status} AND (?{p} IS NULL OR project=?{p}) ORDER BY created_at DESC LIMIT ?{l}",
        p = statuses.len() + 1,
        l = statuses.len() + 2
    );
    let mut values: Vec<rusqlite::types::Value> = statuses.iter().map(|s| rusqlite::types::Value::Text((*s).to_owned())).collect();
    values.push(project.map_or(rusqlite::types::Value::Null, |p| rusqlite::types::Value::Text(p.to_owned())));
    values.push(rusqlite::types::Value::Integer(limit));
    let mut st = db.prepare(&sql)?;
    let rows = st.query_map(rusqlite::params_from_iter(values), row)?.collect();
    rows
}

/// Moves an item from one status to another; false when it was not in `from` any more (decided elsewhere).
pub(crate) fn transition(db: &Connection, id: &str, from: &[&str], to: &str, now: i64, extra: &[(&str, Value)]) -> rusqlite::Result<bool> {
    let current: Option<String> = db.query_row("SELECT status FROM learn_items WHERE id=?1", [id], |r| r.get(0)).optional()?;
    if !current.is_some_and(|c| from.contains(&c.as_str())) {
        return Ok(false);
    }
    let decided = matches!(to, "adopted" | "rejected");
    db.execute(
        "UPDATE learn_items SET status=?2, decided_at=CASE WHEN ?3 THEN ?4 ELSE decided_at END,
           retired_at=CASE WHEN ?2 IN ('retired','superseded') THEN ?4 WHEN ?2 IN ('proposed','blocked') THEN NULL ELSE retired_at END WHERE id=?1",
        params![id, to, decided, now],
    )?;
    for (column, value) in extra {
        // Only the columns a decision writes; never a name from outside.
        let column = match *column {
            "card_id" | "target" | "target_ref" | "base_revision" | "adopted_ref" | "retire_reason" | "lesson" | "scope_kind" | "scope_id"
            | "lint_json" => *column,
            _ => continue,
        };
        let v: rusqlite::types::Value = match value {
            Value::Null => rusqlite::types::Value::Null,
            Value::String(s) => rusqlite::types::Value::Text(s.clone()),
            other => rusqlite::types::Value::Text(other.to_string()),
        };
        db.execute(&format!("UPDATE learn_items SET {column}=?2 WHERE id=?1"), params![id, v])?;
    }
    Ok(true)
}

pub(crate) fn set_card(db: &Connection, id: &str, card: &str) -> rusqlite::Result<()> {
    db.execute("UPDATE learn_items SET card_id=?2 WHERE id=?1", params![id, card])?;
    Ok(())
}

pub(crate) fn set_locked(db: &Connection, id: &str, locked: bool) -> rusqlite::Result<bool> {
    Ok(db.execute("UPDATE learn_items SET locked=?2 WHERE id=?1 AND status='adopted'", params![id, locked])? == 1)
}

/// Whether this lesson was seen before in the project, whatever became of it: the same cue is never proposed twice.
pub(crate) fn seen_cue(db: &Connection, project: &str, cue: &str) -> rusqlite::Result<bool> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM learn_items WHERE project=?1 AND cue_hash=?2)", params![project, cue_hash(cue)], |r| r.get(0))
}

/// The lessons in force for a scope, as (id, "cue → lesson") for the reflector's `<in_force>`, whose numbers a fix
/// names (`replaces: L2`).
pub(crate) fn in_force(db: &Connection, project: &str) -> rusqlite::Result<Vec<(String, String)>> {
    let mut st = db.prepare("SELECT id, coalesce(cue,''), coalesce(lesson,'') FROM learn_items WHERE project=?1 AND status='adopted' ORDER BY created_at DESC LIMIT 60")?;
    let rows = st.query_map([project], |r| Ok((r.get::<_, String>(0)?, format!("{} → {}", r.get::<_, String>(1)?, r.get::<_, String>(2)?))))?.collect();
    rows
}

/// A fix keeps its lesson's cue, so a cue seen before does not make it a repeat; the same corrected text does.
pub(crate) fn seen_fix(db: &Connection, project: &str, cue: &str, lesson: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM learn_items WHERE project=?1 AND cue_hash=?2 AND lower(trim(lesson))=lower(trim(?3)))",
        params![project, cue_hash(cue), lesson],
        |r| r.get(0),
    )
}

/// Records the project skill a lesson is for: its name, its SKILL.md, and for a fix the exact text it replaces.
pub(crate) fn set_skill(db: &Connection, id: &str, name: &str, path: &str, patch_old: Option<&str>) -> rusqlite::Result<()> {
    db.execute("UPDATE learn_items SET skill=?2, skill_path=?3, patch_old=?4 WHERE id=?1", params![id, name, path, patch_old])?;
    Ok(())
}

/// Lessons PPM keeps added to one skill (`references/ppm-lessons.md`), and the cap on them.
pub(crate) fn adopted_in_skill(db: &Connection, skill_path: &str) -> rusqlite::Result<i64> {
    db.query_row(
        "SELECT count(*) FROM learn_items WHERE status='adopted' AND target='skill' AND skill_path=?1 AND patch_old IS NULL",
        [skill_path],
        |r| r.get(0),
    )
}
pub(crate) const CAP_SKILL_LESSONS: i64 = 20;

/// Records which lesson in force a new one corrects (`learn_items.replaces_item`, schema 10).
pub(crate) fn set_replaces(db: &Connection, id: &str, replaced: &str) -> rusqlite::Result<()> {
    db.execute("UPDATE learn_items SET replaces_item=?2 WHERE id=?1", params![id, replaced])?;
    Ok(())
}

/// How many adopted items a target holds in a scope (the caps: 12 rule lines per layer, 30 memories per project).
/// `session`: an agent's own rules are the layer of the chat the lesson was learned in, whatever target the reviewer
/// first picked (`scope_id` follows that first pick, so it is not read here).
pub(crate) fn adopted_count(db: &Connection, project: &str, target: Target, session: &str) -> rusqlite::Result<i64> {
    db.query_row(
        "SELECT count(*) FROM learn_items WHERE project=?1 AND status='adopted' AND target=?2
           AND (?2<>'agent_rules' OR source_session=?3)",
        params![project, target.as_str(), session],
        |r| r.get(0),
    )
}

pub(crate) const CAP_RULE_LINES: i64 = 12;
pub(crate) const CAP_MEMORIES: i64 = 30;

// ---- spend ----

/// The local day spends are counted on.
pub(crate) fn today() -> String {
    jiff::Zoned::now().date().to_string()
}

pub(crate) fn spent(db: &Connection, day: &str) -> rusqlite::Result<(f64, i64)> {
    Ok(db.query_row("SELECT usd, calls FROM learn_spend WHERE day=?1", [day], |r| Ok((r.get(0)?, r.get(0 + 1)?))).optional()?.unwrap_or((0.0, 0)))
}

/// Whether one more review fits today: under the dollar cap and under `MAX_REVIEWS_PER_DAY`.
pub(crate) fn can_spend(db: &Connection, day: &str, cap_usd: f64) -> rusqlite::Result<bool> {
    let (usd, calls) = spent(db, day)?;
    Ok(usd < cap_usd && calls < MAX_REVIEWS_PER_DAY)
}

/// Takes one review's place in today's budget before the call, in one statement, so two presses at once cannot both
/// pass the cap: false when today is already at the dollar cap or at `MAX_REVIEWS_PER_DAY`. `estimate` is charged now
/// and corrected by `settle` once the call's real cost is known.
pub(crate) fn reserve(db: &Connection, day: &str, cap_usd: f64, estimate: f64) -> rusqlite::Result<bool> {
    if cap_usd <= 0.0 {
        return Ok(false);
    }
    let changed = db.execute(
        "INSERT INTO learn_spend(day,usd,calls) VALUES(?1,?2,1)
         ON CONFLICT(day) DO UPDATE SET usd=usd+?2, calls=calls+1 WHERE usd < ?3 AND calls < ?4",
        params![day, estimate.max(0.0), cap_usd, MAX_REVIEWS_PER_DAY],
    )?;
    Ok(changed == 1)
}

/// Replaces a reservation's estimate with what the call cost (`delta` = cost − estimate).
pub(crate) fn settle(db: &Connection, day: &str, delta: f64) -> rusqlite::Result<()> {
    db.execute("UPDATE learn_spend SET usd=MAX(0, usd+?2) WHERE day=?1", params![day, delta])?;
    Ok(())
}

pub(crate) fn charge(db: &Connection, day: &str, usd: f64) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO learn_spend(day,usd,calls) VALUES(?1,?2,1) ON CONFLICT(day) DO UPDATE SET usd=usd+?2, calls=calls+1",
        params![day, usd.max(0.0)],
    )?;
    Ok(())
}

// ---- back-off ----

/// Whether this trigger may run: always, until `BACKOFF_AFTER` answers in a row taught nothing; then every 3rd.
pub(crate) fn take_turn(db: &Connection, project: &str) -> rusqlite::Result<bool> {
    let (misses, skipped): (i64, i64) =
        db.query_row("SELECT misses, skipped FROM learn_backoff WHERE project=?1", [project], |r| Ok((r.get(0)?, r.get(1)?))).optional()?.unwrap_or((0, 0));
    if misses < BACKOFF_AFTER {
        return Ok(true);
    }
    let run = skipped + 1 >= BACKOFF_EVERY;
    db.execute(
        "INSERT INTO learn_backoff(project,misses,skipped) VALUES(?1,?2,?3) ON CONFLICT(project) DO UPDATE SET skipped=?3",
        params![project, misses, if run { 0 } else { skipped + 1 }],
    )?;
    Ok(run)
}

/// After an answer: a lesson the user saved resets the back-off; `NO_ENTRY`, an unreadable answer or Not useful adds a miss.
pub(crate) fn note_answer(db: &Connection, project: &str, useful: bool) -> rusqlite::Result<()> {
    if useful {
        db.execute("DELETE FROM learn_backoff WHERE project=?1", [project])?;
    } else {
        db.execute(
            "INSERT INTO learn_backoff(project,misses,skipped) VALUES(?1,1,0) ON CONFLICT(project) DO UPDATE SET misses=misses+1",
            [project],
        )?;
    }
    Ok(())
}

// ---- review clock ----

pub(crate) fn reviewed_recently(db: &Connection, session: &str, now: i64) -> rusqlite::Result<bool> {
    let at: Option<i64> = db.query_row("SELECT at FROM learn_reviews WHERE session_id=?1", [session], |r| r.get(0)).optional()?;
    Ok(at.is_some_and(|at| now - at < REVIEW_EVERY_MS))
}

pub(crate) fn note_review(db: &Connection, session: &str, now: i64) -> rusqlite::Result<()> {
    db.execute("INSERT INTO learn_reviews(session_id,at) VALUES(?1,?2) ON CONFLICT(session_id) DO UPDATE SET at=?2", params![session, now])?;
    Ok(())
}

// ---- retention ----

/// Rejected and blocked rows keep only their cue hash after 90 days; retired rows go after a year; old spend rows and
/// review times go too.
pub(crate) fn prune(db: &Connection, now: i64) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE learn_items SET cue=NULL, lesson=NULL, evidence=NULL, lint_json=NULL, source_turns_json=NULL
         WHERE status IN ('rejected','blocked') AND coalesce(decided_at, created_at) < ?1 AND lesson IS NOT NULL",
        [now - FORGET_TEXT_MS],
    )?;
    db.execute("DELETE FROM learn_items WHERE status IN ('retired','superseded') AND retired_at < ?1", [now - KEEP_RETIRED_MS])?;
    db.execute("DELETE FROM learn_reviews WHERE at < ?1", [now - REVIEW_EVERY_MS])?;
    let cutoff = jiff::Zoned::now().date().checked_sub(jiff::Span::new().days(400)).map(|d| d.to_string()).unwrap_or_default();
    db.execute("DELETE FROM learn_spend WHERE day < ?1", [cutoff])?;
    Ok(())
}

/// A deleted chat takes its proposals with it; adopted items stay, because their rules or memory still stand.
pub(crate) fn forget_session(db: &Connection, session: &str) -> rusqlite::Result<()> {
    db.execute("DELETE FROM learn_items WHERE source_session=?1 AND status IN ('proposed','blocked')", [session])?;
    db.execute("DELETE FROM learn_reviews WHERE session_id=?1", [session])?;
    Ok(())
}

pub(crate) fn forget_project(db: &Connection, project: &str) -> rusqlite::Result<()> {
    db.execute("DELETE FROM learn_items WHERE project=?1", [project])?;
    db.execute("DELETE FROM learn_backoff WHERE project=?1", [project])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> (tempfile::TempDir, crate::storage::Db) {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::storage::open(tmp.path()).unwrap();
        (tmp, db)
    }
    fn lesson(cue: &str) -> Lesson {
        Lesson { cue: cue.into(), lesson: "Take the lock.".into(), evidence: "t-1".into(), confidence: "high".into(), target: Target::AgentRules }
    }
    fn add(db: &Connection, cue: &str, status: &str, now: i64) -> String {
        let l = lesson(cue);
        insert(db, &NewItem { project: "p", scope_kind: "self", scope_id: "s1", lesson: &l, status, lint: &[], source_session: "s1",
            source_turns: &["t-1".into()], cost_usd: Some(0.01), now }).unwrap()
    }

    /// The Learning window asks with no status: every item, not none (`IN ()` matches nothing).
    #[test]
    fn listing_without_a_status_lists_every_status() {
        let (_t, db) = db();
        add(&db, "one", "proposed", 1);
        add(&db, "two", "blocked", 2);
        assert_eq!(list(&db, Some("p"), &[], 10).unwrap().len(), 2);
        assert_eq!(list(&db, None, &["blocked"], 10).unwrap().len(), 1);
        assert!(list(&db, Some("q"), &[], 10).unwrap().is_empty());
    }

    #[test]
    fn an_item_moves_once_and_a_seen_cue_is_not_proposed_again() {
        let (_t, db) = db();
        let id = add(&db, "Running cargo, here!", "proposed", 10);
        assert!(seen_cue(&db, "p", "running cargo here").unwrap());
        assert!(!seen_cue(&db, "other", "running cargo here").unwrap());
        assert!(transition(&db, &id, &["proposed"], "adopted", 20, &[("adopted_ref", json!("m-1")), ("evil; DROP", json!("x"))]).unwrap());
        assert!(!transition(&db, &id, &["proposed"], "rejected", 30, &[]).unwrap(), "decided once");
        let v = get(&db, &id).unwrap().unwrap();
        assert_eq!((v["status"].as_str(), v["adoptedRef"].as_str(), v["decidedAt"].as_i64()), (Some("adopted"), Some("m-1"), Some(20)));
        assert_eq!(in_force(&db, "p").unwrap(), vec![(id.clone(), "Running cargo, here! → Take the lock.".to_owned())]);
        assert!(!seen_fix(&db, "p", "running cargo here", "Take the 12G lock.").unwrap(), "a corrected text is no repeat");
        assert!(seen_fix(&db, "p", "running cargo here", " take the lock. ").unwrap());
        let fix = add(&db, "Running cargo, here!", "proposed", 11);
        set_replaces(&db, &fix, &id).unwrap();
        let v = get(&db, &fix).unwrap().unwrap();
        assert_eq!((v["replaces"].as_str(), v["replacesLesson"].as_str()), (Some(id.as_str()), Some("Take the lock.")));
        assert_eq!(adopted_count(&db, "p", Target::AgentRules, "s1").unwrap(), 1);
        assert_eq!(list(&db, Some("p"), &["adopted"], 10).unwrap().len(), 1);
        assert_eq!(list(&db, None, &["proposed"], 10).unwrap().len(), 1, "only the fix waits");
        assert!(set_locked(&db, &id, true).unwrap());
    }

    #[test]
    fn spend_is_capped_by_dollars_and_by_calls() {
        let (_t, db) = db();
        assert!(can_spend(&db, "2026-12-15", 0.05).unwrap());
        charge(&db, "2026-12-15", 0.03).unwrap();
        charge(&db, "2026-12-15", 0.03).unwrap();
        assert!(!can_spend(&db, "2026-12-15", 0.05).unwrap());
        assert!(can_spend(&db, "2026-12-16", 0.05).unwrap(), "a new day");
        for _ in 0..MAX_REVIEWS_PER_DAY {
            charge(&db, "2026-12-17", 0.0).unwrap();
        }
        assert!(!can_spend(&db, "2026-12-17", 100.0).unwrap(), "30 calls a day at most");
    }

    #[test]
    fn a_reservation_holds_its_place_so_presses_at_once_stop_at_the_cap() {
        let (_t, db) = db();
        // Cap 0.05, estimate 0.02: three reservations made before any call settles fit, the fourth does not.
        assert!(reserve(&db, "d", 0.05, 0.02).unwrap());
        assert!(reserve(&db, "d", 0.05, 0.02).unwrap());
        assert!(reserve(&db, "d", 0.05, 0.02).unwrap());
        assert!(!reserve(&db, "d", 0.05, 0.02).unwrap(), "0.06 reserved is over the cap");
        assert_eq!(spent(&db, "d").unwrap().1, 3);
        // Calls cost less than estimated: settling frees room again.
        for _ in 0..3 {
            settle(&db, "d", 0.005 - 0.02).unwrap();
        }
        assert!((spent(&db, "d").unwrap().0 - 0.015).abs() < 1e-9);
        assert!(reserve(&db, "d", 0.05, 0.02).unwrap());
        assert!(!reserve(&db, "e", 0.0, 0.02).unwrap(), "no budget, no review");
        for _ in 0..MAX_REVIEWS_PER_DAY {
            assert!(reserve(&db, "f", 100.0, 0.0).unwrap());
        }
        assert!(!reserve(&db, "f", 100.0, 0.0).unwrap(), "30 calls a day at most");
    }

    #[test]
    fn after_ten_misses_only_every_third_trigger_runs_and_a_saved_lesson_resets() {
        let (_t, db) = db();
        for _ in 0..10 {
            assert!(take_turn(&db, "p").unwrap());
            note_answer(&db, "p", false).unwrap();
        }
        let runs: Vec<bool> = (0..6).map(|_| take_turn(&db, "p").unwrap()).collect();
        assert_eq!(runs, vec![false, false, true, false, false, true]);
        note_answer(&db, "p", true).unwrap();
        assert!(take_turn(&db, "p").unwrap());
    }

    #[test]
    fn one_review_per_chat_per_six_hours() {
        let (_t, db) = db();
        assert!(!reviewed_recently(&db, "s", 0).unwrap());
        note_review(&db, "s", 1_000).unwrap();
        assert!(reviewed_recently(&db, "s", 1_000 + REVIEW_EVERY_MS - 1).unwrap());
        assert!(!reviewed_recently(&db, "s", 1_000 + REVIEW_EVERY_MS).unwrap());
    }

    #[test]
    fn rejected_text_is_forgotten_after_ninety_days_but_its_cue_still_blocks_a_repeat() {
        let (_t, db) = db();
        let id = add(&db, "old cue", "rejected", 0);
        prune(&db, FORGET_TEXT_MS + 1).unwrap();
        let v = get(&db, &id).unwrap().unwrap();
        assert!(v["lesson"].is_null() && v["cue"].is_null());
        assert!(seen_cue(&db, "p", "old cue").unwrap());
    }

    #[test]
    fn deleting_a_chat_takes_its_open_proposals_but_not_what_was_adopted() {
        let (_t, db) = db();
        let open = add(&db, "a", "proposed", 1);
        let kept = add(&db, "b", "proposed", 1);
        transition(&db, &kept, &["proposed"], "adopted", 2, &[]).unwrap();
        forget_session(&db, "s1").unwrap();
        assert!(get(&db, &open).unwrap().is_none());
        assert!(get(&db, &kept).unwrap().is_some());
        forget_project(&db, "p").unwrap();
        assert!(get(&db, &kept).unwrap().is_none());
    }
}
