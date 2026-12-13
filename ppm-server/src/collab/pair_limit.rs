//! The limit on automatic messages between two chats (`send_to_session` between chats of a project): a switch, the
//! number every pair gets, and numbers set for one project or one pair of chats, all under `ai.session_collab`.
//!
//! - `pairLimitOn` (absent = on): off means no pair of chats is ever stopped.
//! - `maxAutoMessagesPerPair`: the number every pair gets (1..200, default 20).
//! - `projectPairLimits`: `{ "<project name>": n }`, the number for every pair of chats in that project.
//! - `pairLimits`: `{ "<id>|<id>": n }` (ids sorted), the number for one pair, ahead of its project's.
//!
//! In the two maps `n` is 0..200 and 0 means no limit for that project or pair. The PPM Assistant's own messages to
//! manager chats have a budget of their own (`assistant_guards`) and are not counted here.
//!
//! The number is per window (`pairLimitWindowMinutes`, 5..1440, default 60): a pair's count starts with its first
//! message and starts again once the window has passed. Before that it counted over the pair's whole life, so two
//! chats that had worked together for weeks were stopped mid-task (a DR window, 12/12/2026).
//!
//! Two kinds of message never wait on the limit:
//! - one forwarding the user's own answer on a decision card (OK, or an option): each such answer delivered to a chat
//!   lets that chat's next message that the limit would hold go through uncounted, within `CARD_ANSWER_CREDIT_MS`
//!   (`note_card_answer`, `take_card_answer_credit`; given back when the send fails);
//! - any message of a pair the user allowed "until the task closes" on the limit card (`collab_pair_task_grants`),
//!   while that task is open.
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use std::sync::{LazyLock, Mutex};

/// How long after the user's card answer reaches a chat its one uncounted message stays available.
pub(crate) const CARD_ANSWER_CREDIT_MS: i64 = 30 * 60_000;
/// Most unspent card answers kept in all; the oldest go first.
const MAX_CREDITS: usize = 500;

pub(crate) const MAX: i64 = 200;
/// How many numbers each map holds at most: a project or pair past this is refused rather than stored.
const MAX_OVERRIDES: usize = 500;
const MAX_KEY_CHARS: usize = 300;

/// The map key of a pair: both ids, sorted, joined by `|` (the order `collab_budget` keeps them in).
pub(crate) fn pair_key(a: &str, b: &str) -> String {
    if a < b { format!("{a}|{b}") } else { format!("{b}|{a}") }
}

/// Whether pairs of chats are limited at all.
pub(crate) fn limit_on(ai: &Value) -> bool {
    ai["session_collab"]["pairLimitOn"] != false
}

/// A stored per-project or per-pair number as it applies: a finite number rounded and held to 0..200.
fn stored_override(v: &Value) -> Option<i64> {
    v.as_f64().filter(|n| n.is_finite()).map(|n| ((n + 0.5).floor() as i64).clamp(0, MAX))
}

/// The number set for `project`, if any (0 = no limit).
pub(crate) fn project_override(ai: &Value, project: &str) -> Option<i64> {
    stored_override(&ai["session_collab"]["projectPairLimits"][project])
}

/// The number set for the pair `key` (`pair_key`), if any (0 = no limit).
pub(crate) fn pair_override(ai: &Value, key: &str) -> Option<i64> {
    stored_override(&ai["session_collab"]["pairLimits"][key])
}

/// How many automatic messages the pair `a`, `b` of `project` may send before the user is asked; `None` = no limit.
pub(crate) fn resolve(ai: &Value, project: &str, a: &str, b: &str) -> Option<i64> {
    if !limit_on(ai) {
        return None;
    }
    let n = pair_override(ai, &pair_key(a, b))
        .or_else(|| project_override(ai, project))
        .unwrap_or_else(|| super::collab_setting(ai, "maxAutoMessagesPerPair"));
    (n > 0).then_some(n)
}

/// The window a pair's count runs over, in minutes.
pub(crate) fn window_minutes(ai: &Value) -> i64 {
    super::collab_setting(ai, "pairLimitWindowMinutes")
}

/// Starts a new window for the pair when its last one has passed (or it has none): `used` and `extra` go back to 0.
pub(crate) fn roll_window(db: &Connection, first: &str, second: &str, now_ms: i64, window_minutes: i64) -> rusqlite::Result<()> {
    db.execute("INSERT OR IGNORE INTO collab_budget(first,second,window_start) VALUES(?1,?2,?3)", params![first, second, now_ms])?;
    db.execute(
        "UPDATE collab_budget SET used=0,extra=0,window_start=?3 WHERE first=?1 AND second=?2 AND window_start<=?3-?4",
        params![first, second, now_ms, window_minutes * 60_000],
    )?;
    Ok(())
}

/// The user's card answers delivered to a chat and not yet spent on a message: every id of the chat, and when.
static CARD_ANSWERS: LazyLock<Mutex<Vec<(Vec<String>, i64)>>> = LazyLock::new(Default::default);

/// The user's OK or option on a card was delivered to the chat `sessions` names (all its ids).
pub(crate) fn note_card_answer(sessions: &[&str], now_ms: i64) {
    let ids: Vec<String> = sessions.iter().filter(|s| !s.is_empty()).map(|s| s.to_string()).collect();
    if ids.is_empty() {
        return;
    }
    let mut credits = CARD_ANSWERS.lock().unwrap();
    credits.retain(|(_, at)| now_ms - at < CARD_ANSWER_CREDIT_MS);
    credits.push((ids, now_ms));
    if credits.len() > MAX_CREDITS {
        credits.remove(0);
    }
}

/// Spends one of the sender's fresh card-answer credits, if it has one: the message it sends is then not counted.
pub(crate) fn take_card_answer_credit(sessions: &[&str], now_ms: i64) -> bool {
    let mut credits = CARD_ANSWERS.lock().unwrap();
    credits.retain(|(_, at)| now_ms - at < CARD_ANSWER_CREDIT_MS);
    match credits.iter().position(|(ids, _)| ids.iter().any(|id| sessions.contains(&id.as_str()))) {
        Some(i) => {
            credits.remove(i);
            true
        }
        None => false,
    }
}

/// The open task the pair works on, if any: a task whose working chat is one of the two (`ids` = every id of both).
/// `(id, "project/number", title)`.
pub(crate) fn linked_task(db: &Connection, ids: &[&str]) -> rusqlite::Result<Option<(String, String, String)>> {
    let list = serde_json::to_string(ids).unwrap_or_else(|_| "[]".into());
    db.query_row(
        "SELECT t.id,coalesce(p.name,t.project_key)||'/'||t.number,t.title FROM tasks t
         JOIN task_statuses s ON s.id=t.status_id LEFT JOIN projects p ON p.path=t.project_key
         WHERE t.deleted_at IS NULL AND s.base_group<>'closed' AND t.working_session_id IN (SELECT value FROM json_each(?1))
           AND t.working_session_id NOT IN (SELECT session_id FROM manager_chats)
         ORDER BY t.updated_at DESC LIMIT 1",
        [list],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()
}

/// Whether the user allowed this pair without limit until a task that is still open closes.
pub(crate) fn task_grant_open(db: &Connection, first: &str, second: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM collab_pair_task_grants g JOIN tasks t ON t.id=g.task_id JOIN task_statuses s ON s.id=t.status_id
         WHERE g.first=?1 AND g.second=?2 AND t.deleted_at IS NULL AND s.base_group<>'closed')",
        params![first, second],
        |r| r.get(0),
    )
}

/// The user's "Allow until the task closes" on a limit card.
pub(crate) fn grant_until_task_closes(db: &Connection, first: &str, second: &str, task_id: &str, now_ms: i64) -> rusqlite::Result<()> {
    db.execute(
        "INSERT OR IGNORE INTO collab_pair_task_grants(first,second,task_id,granted_at) VALUES(?1,?2,?3,?4)",
        params![first, second, task_id, now_ms],
    )?;
    Ok(())
}

/// A limit as a comparable size: `None` (no limit) is the largest.
pub(crate) fn rank(limit: Option<i64>) -> i64 {
    limit.unwrap_or(i64::MAX)
}

/// Pairs listed besides the ones with a number set: the most recent that have talked.
const MAX_LISTED_PAIRS: i64 = 100;

/// `(pair key, project, title, title)` for every pair with a number set, then the most recent pairs that have talked.
pub(crate) fn listed_pairs(db: &Connection, settings: &Value) -> Vec<(String, String, String, String)> {
    let mut keys: Vec<String> = settings["session_collab"]["pairLimits"].as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default();
    let talked: Vec<String> = db
        .prepare("SELECT first || '|' || second FROM collab_budget ORDER BY rowid DESC LIMIT ?1")
        .and_then(|mut st| st.query_map([MAX_LISTED_PAIRS], |r| r.get::<_, String>(0))?.collect())
        .unwrap_or_default();
    for k in talked {
        if !keys.contains(&k) {
            keys.push(k);
        }
    }
    keys.into_iter()
        .filter_map(|key| {
            let (a, b) = key.split_once('|')?;
            let (pa, ta) = session_row(db, a);
            let (pb, tb) = session_row(db, b);
            Some((key.clone(), pa.or(pb).unwrap_or_default(), ta, tb))
        })
        .collect()
}

/// A session's project and title, or its id when the session is gone.
fn session_row(db: &Connection, id: &str) -> (Option<String>, String) {
    db.query_row(
        "SELECT c.project, coalesce(t.title, c.title) FROM chat_sessions c LEFT JOIN session_titles t ON t.session_id=c.id WHERE c.id=?1",
        [id],
        |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?)),
    )
    .map(|(p, t)| (p, t.filter(|t| !t.trim().is_empty()).unwrap_or_else(|| id.to_owned())))
    .unwrap_or_else(|_| (None, id.to_owned()))
}


/// `GET /api/sessions-collab/pair-limits`: what Settings → Session collaboration lists to edit: the window, the global
/// number, each registered project's number and every pair with a number or recent messages, with its count.
pub(crate) async fn overview(axum::extract::State(s): axum::extract::State<crate::Server>) -> crate::api::Reply {
    crate::api::db(s, |db| {
        let ai = crate::chat::prepare::config(db)?;
        let projects: Vec<Value> = db
            .prepare("SELECT name FROM projects ORDER BY sort_order, name")?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .map(|name| json!({"limit": project_override(&ai, &name), "name": name}))
            .collect();
        let mut pairs = Vec::new();
        for (key, project, title_a, title_b) in listed_pairs(db, &ai) {
            let (a, b) = key.split_once('|').unwrap_or((&key, ""));
            let used: i64 = db
                .query_row(
                    "SELECT CASE WHEN window_start>?3-?4 THEN used ELSE 0 END FROM collab_budget WHERE first=?1 AND second=?2",
                    params![a, b, jiff::Timestamp::now().as_millisecond(), window_minutes(&ai) * 60_000],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0);
            pairs.push(json!({"key":key,"project":project,"titles":[title_a,title_b],"limit":pair_override(&ai,&key),"used":used}));
        }
        Ok(crate::api::ok(json!({
            "pairLimitOn": limit_on(&ai),
            "global": super::collab_setting(&ai, "maxAutoMessagesPerPair"),
            "windowMinutes": window_minutes(&ai),
            "projects": projects,
            "pairs": pairs,
        })))
    })
    .await
}

/// `PUT /api/settings/ai`'s check of one of the two maps: `patch` names projects or pairs with a number (0..200) or
/// `null` to drop it. Answers the whole map as it is to be stored.
pub(crate) fn patch_overrides(name: &str, current: &Value, patch: &Value) -> Result<Value, String> {
    let Some(patch) = patch.as_object() else { return Err(format!("session_collab.{name} must be an object")) };
    let mut out: Map<String, Value> = current.as_object().cloned().unwrap_or_default();
    for (key, value) in patch {
        let bad_key = key.trim().is_empty()
            || key.chars().count() > MAX_KEY_CHARS
            || (name == "pairLimits" && key.split('|').filter(|id| !id.is_empty()).count() != 2);
        if bad_key {
            let what = if name == "pairLimits" { "two session ids joined by |" } else { "a project name" };
            return Err(format!("session_collab.{name} keys must be {what}"));
        }
        let stored_key = if name == "pairLimits" {
            let mut ids = key.split('|');
            pair_key(ids.next().unwrap_or(""), ids.next().unwrap_or(""))
        } else {
            key.clone()
        };
        if value.is_null() {
            out.remove(&stored_key);
            continue;
        }
        let n = value
            .as_f64()
            .filter(|n| n.is_finite())
            .ok_or_else(|| format!("session_collab.{name}.{key} must be a number from 0 to {MAX}, or null"))?;
        out.insert(stored_key, json!((n.round() as i64).clamp(0, MAX)));
    }
    if out.len() > MAX_OVERRIDES {
        return Err(format!("session_collab.{name} holds at most {MAX_OVERRIDES} entries"));
    }
    Ok(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pair_takes_its_own_number_then_its_projects_then_the_global_one() {
        let ai = json!({"session_collab":{"maxAutoMessagesPerPair":20,"projectPairLimits":{"web":5,"open":0},"pairLimits":{"a|b":50,"c|d":0}}});
        assert_eq!(resolve(&ai, "ppm", "x", "y"), Some(20), "nothing set: the global number");
        assert_eq!(resolve(&ai, "web", "x", "y"), Some(5), "the project's number");
        assert_eq!(resolve(&ai, "web", "b", "a"), Some(50), "the pair's number wins, whichever way round");
        assert_eq!(resolve(&ai, "open", "x", "y"), None, "0 for a project is no limit");
        assert_eq!(resolve(&ai, "web", "c", "d"), None, "0 for a pair is no limit");
        assert_eq!(resolve(&json!({}), "ppm", "x", "y"), Some(20), "the default");
        let off = json!({"session_collab":{"pairLimitOn":false,"pairLimits":{"a|b":3}}});
        assert_eq!(resolve(&off, "ppm", "a", "b"), None, "switched off, nothing is limited");
        let odd = json!({"session_collab":{"projectPairLimits":{"web":"5","big":900}}});
        assert_eq!(resolve(&odd, "web", "x", "y"), Some(20), "a stored string is ignored");
        assert_eq!(resolve(&odd, "big", "x", "y"), Some(200), "a stored number is held to 200");
        assert!(rank(None) > rank(Some(200)));
    }

    fn scratch() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("../tasks/schema.sql")).unwrap();
        db.execute_batch(
            "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES('/nx','/nx','mgr','claude','user',0);
             CREATE TABLE projects(name TEXT, path TEXT);
             CREATE TABLE collab_budget(first TEXT NOT NULL,second TEXT NOT NULL,used INTEGER NOT NULL DEFAULT 0,extra INTEGER NOT NULL DEFAULT 0,window_start INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(first,second));
             CREATE TABLE collab_pair_task_grants(first TEXT NOT NULL,second TEXT NOT NULL,task_id TEXT NOT NULL,granted_at INTEGER NOT NULL,PRIMARY KEY(first,second,task_id));
             INSERT INTO projects VALUES('nx','/nx');
             INSERT INTO task_statuses(id,project_key,name,base_group) VALUES('open','/nx','To do','active'),('done','/nx','Done','closed');
             INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,working_session_id,created_at,updated_at)
               VALUES('t1','/nx',464,'DR','open','now','must','dr',0,0);",
        )
        .unwrap();
        db
    }

    #[test]
    fn a_pairs_count_starts_again_when_its_window_has_passed() {
        let db = scratch();
        let used = |db: &Connection| db.query_row("SELECT used FROM collab_budget WHERE first='a'", [], |r| r.get::<_, i64>(0)).unwrap();
        roll_window(&db, "a", "b", 1_000, 60).unwrap();
        db.execute("UPDATE collab_budget SET used=20,extra=5", []).unwrap();
        roll_window(&db, "a", "b", 1_000 + 59 * 60_000, 60).unwrap();
        assert_eq!(used(&db), 20, "still inside the hour");
        roll_window(&db, "a", "b", 1_000 + 60 * 60_000, 60).unwrap();
        assert_eq!(used(&db), 0, "a new window");
        db.execute("UPDATE collab_budget SET window_start=0,used=300", []).unwrap();
        roll_window(&db, "a", "b", 1_797_000_000_000, 60).unwrap();
        assert_eq!(used(&db), 0, "a lifetime count from before windows starts again at once");
        assert_eq!(window_minutes(&json!({})), 60);
        assert_eq!(window_minutes(&json!({"session_collab":{"pairLimitWindowMinutes":2}})), 5);
    }

    #[test]
    fn a_card_answer_lets_its_chat_send_one_message_uncounted_for_half_an_hour() {
        note_card_answer(&["mgr-x", "mgr-x-live"], 0);
        assert!(!take_card_answer_credit(&["other"], 10), "another chat has none");
        assert!(take_card_answer_credit(&["mgr-x-live"], 10), "found by any of the chat's ids");
        assert!(!take_card_answer_credit(&["mgr-x"], 10), "one message per answer");
        note_card_answer(&["mgr-y"], 0);
        assert!(!take_card_answer_credit(&["mgr-y"], CARD_ANSWER_CREDIT_MS), "too late");
    }

    #[test]
    fn a_task_grant_holds_while_its_task_is_open() {
        let db = scratch();
        assert_eq!(linked_task(&db, &["mgr", "dr"]).unwrap().map(|t| t.1), Some("nx/464".into()));
        assert_eq!(linked_task(&db, &["mgr", "x"]).unwrap(), None);
        db.execute("INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,working_session_id,created_at,updated_at) VALUES('t2','/nx',1,'Umbrella','open','later','nice','mgr',0,9)", []).unwrap();
        assert_eq!(linked_task(&db, &["mgr", "dr"]).unwrap().map(|t| t.1), Some("nx/464".into()), "never the manager's own task, newer or not");
        assert!(!task_grant_open(&db, "dr", "mgr").unwrap());
        grant_until_task_closes(&db, "dr", "mgr", "t1", 1).unwrap();
        assert!(task_grant_open(&db, "dr", "mgr").unwrap());
        db.execute("UPDATE tasks SET status_id='done'", []).unwrap();
        assert!(!task_grant_open(&db, "dr", "mgr").unwrap(), "the task closed");
        assert_eq!(linked_task(&db, &["mgr", "dr"]).unwrap(), None);
    }

    #[test]
    fn a_patch_adds_changes_and_drops_numbers_and_refuses_bad_ones() {
        let now = json!({"web":5,"api":7});
        let out = patch_overrides("projectPairLimits", &now, &json!({"web":null,"api":250,"new":2.6})).unwrap();
        assert_eq!(out, json!({"api":200,"new":3}));
        let pairs = patch_overrides("pairLimits", &Value::Null, &json!({"z|a":4})).unwrap();
        assert_eq!(pairs, json!({"a|z":4}), "a pair is stored in sorted order");
        assert_eq!(patch_overrides("pairLimits", &pairs, &json!({"z|a":null})).unwrap(), json!({}), "and dropped whichever way it is named");
        assert!(patch_overrides("pairLimits", &Value::Null, &json!({"lonely":4})).is_err());
        assert!(patch_overrides("pairLimits", &Value::Null, &json!({"a|b|c":4})).is_err());
        assert!(patch_overrides("projectPairLimits", &Value::Null, &json!({" ":4})).is_err());
        assert!(patch_overrides("projectPairLimits", &Value::Null, &json!({"web":"4"})).is_err());
        assert!(patch_overrides("projectPairLimits", &Value::Null, &json!(["web"])).is_err());
        let many: Map<String, Value> = (0..=MAX_OVERRIDES).map(|i| (format!("p{i}"), json!(1))).collect();
        assert!(patch_overrides("projectPairLimits", &Value::Null, &Value::Object(many)).is_err());
    }
}
