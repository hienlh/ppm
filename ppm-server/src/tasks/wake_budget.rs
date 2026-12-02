//! The send budget PPM's own "wake the manager" turns are charged to: an hourly and a daily limit and a
//! per-manager limit, counted under one sender per project (`ppm-tasks:<project key>`), so one busy project
//! never pauses another's wakes. Quiet hours do not hold these (the user asked for the wake, or a check found
//! trouble while the phone card waits). The state survives a restart in the `ppm_tasks_wake_budget_state`
//! settings row (`{version:1,sends,paused,pairs}`, the reference's shape); the user asking for a wake, or
//! writing in the manager chat, restarts the project's count and lifts its pause.
//!
//! The reference keeps the state in memory and persists after every change. Here every reservation is one
//! `BEGIN IMMEDIATE` transaction over the row, so requests arriving together cannot all pass the check, and a
//! second process (the CLI) sees the same counts.
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

pub(super) const ROW: &str = "ppm_tasks_wake_budget_state";
const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
pub(super) const SENDS_PER_HOUR: usize = 6;
pub(super) const SENDS_PER_DAY: usize = 20;
const ASK: &str = "Tell the user what you wanted to ask.";

/// The budget sender of one project.
pub(super) fn sender(project_key: &str) -> String {
    format!("ppm-tasks:{project_key}")
}

/// One counted wake, given back with [`release`] when the message did not go.
pub(super) struct Reservation {
    sender: String,
    manager: String,
    at: i64,
}

#[derive(Default)]
struct State {
    sends: BTreeMap<String, Vec<i64>>,
    paused: Vec<String>,
    pairs: BTreeMap<String, i64>,
    dirty: bool,
}

fn pair_key(sender: &str, manager: &str) -> String {
    format!("{sender} {manager}")
}

fn within(list: &[i64], ms: i64, now: i64) -> usize {
    list.iter().filter(|t| now - **t < ms).count()
}

impl State {
    fn load(db: &Connection) -> rusqlite::Result<State> {
        let raw: Option<String> = db
            .query_row("SELECT value FROM settings WHERE key=?", [ROW], |r| r.get(0))
            .optional()?;
        let mut state = State::default();
        let Some(Value::Object(raw)) = raw.and_then(|r| serde_json::from_str::<Value>(&r).ok()) else {
            return Ok(state);
        };
        if raw.get("version") != Some(&json!(1)) {
            return Ok(state);
        }
        for (id, list) in raw.get("sends").and_then(Value::as_object).into_iter().flatten() {
            if let Some(list) = list.as_array() {
                state.sends.insert(id.clone(), list.iter().filter_map(Value::as_f64).filter(|t| t.is_finite()).map(|t| t as i64).collect());
            }
        }
        for id in raw.get("paused").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
            if !state.paused.iter().any(|p| p == id) {
                state.paused.push(id.to_owned());
            }
        }
        for (key, n) in raw.get("pairs").and_then(Value::as_object).into_iter().flatten() {
            if let Some(n) = n.as_i64().filter(|n| *n > 0) {
                state.pairs.insert(key.clone(), n);
            }
        }
        Ok(state)
    }

    fn save(&self, db: &Connection, now: i64) -> rusqlite::Result<()> {
        let mut sends = Map::new();
        for (id, list) in &self.sends {
            let kept: Vec<i64> = list.iter().copied().filter(|t| now - t < DAY).collect();
            if !kept.is_empty() {
                sends.insert(id.clone(), json!(kept));
            }
        }
        let pairs: BTreeMap<&String, &i64> = self.pairs.iter().filter(|(_, n)| **n > 0).collect();
        let value = json!({"version":1,"sends":sends,"paused":self.paused,"pairs":pairs}).to_string();
        db.execute(
            "INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![ROW, value],
        )?;
        Ok(())
    }

    /// The user wrote in `id`: its pairs count afresh, and a sender paused there resumes.
    fn user_wrote(&mut self, id: &str) {
        let before = self.pairs.len();
        self.pairs.retain(|key, _| !key.split(' ').any(|part| part == id));
        let resumed = self.paused.iter().any(|p| p == id);
        self.paused.retain(|p| p != id);
        if self.pairs.len() != before || resumed {
            self.dirty = true;
        }
    }

    fn pause(&mut self, sender: &str, text: &str) -> String {
        if !self.paused.iter().any(|p| p == sender) {
            self.paused.push(sender.to_owned());
        }
        self.dirty = true;
        format!("Refused: PPM Assistant has used {text} on its own and is paused until the user replies. {ASK}")
    }

    /// Counts one message, or says why it may not go. A budget running out pauses the sender.
    fn reserve(&mut self, sender: &str, manager: &str, pair_limit: i64, now: i64) -> Result<(), String> {
        let list: Vec<i64> = self.sends.get(sender).into_iter().flatten().copied().filter(|t| now - t < DAY).collect();
        self.sends.insert(sender.to_owned(), list.clone());
        if self.paused.iter().any(|p| p == sender) {
            return Err("Refused: PPM Assistant has paused messaging manager chats on its own until the user replies. Tell the user what you wanted to ask.".into());
        }
        if within(&list, HOUR, now) >= SENDS_PER_HOUR {
            return Err(self.pause(sender, &format!("its {SENDS_PER_HOUR} messages an hour")));
        }
        if within(&list, DAY, now) >= SENDS_PER_DAY {
            return Err(self.pause(sender, &format!("its {SENDS_PER_DAY} messages a day")));
        }
        let key = pair_key(sender, manager);
        if self.pairs.get(&key).copied().unwrap_or(0) >= pair_limit {
            return Err(self.pause(sender, "the limit of messages to one manager chat"));
        }
        self.sends.get_mut(sender).expect("just inserted").push(now);
        *self.pairs.entry(key).or_insert(0) += 1;
        self.dirty = true;
        Ok(())
    }
}

/// `maxAutoMessagesPerPair` of the AI settings as the reference resolves it: a finite number rounded and held to 1..200,
/// anything else the default 20.
pub(super) fn pair_limit(ai: &Value) -> i64 {
    match ai["session_collab"]["maxAutoMessagesPerPair"].as_f64().filter(|n| n.is_finite()) {
        Some(n) => ((n + 0.5).floor() as i64).clamp(1, 200),
        None => 20,
    }
}

/// Counts one wake of the project's manager, or says why it may not go. A wake the user asked for (`by_user`) first lifts
/// the project's pause and restarts its pair count, as the user typing would.
pub(super) fn reserve(
    db: &mut Connection,
    project_key: &str,
    manager: &str,
    by_user: bool,
    pair_limit: i64,
    now: i64,
) -> Result<Result<Reservation, String>, rusqlite::Error> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let sender = sender(project_key);
    let mut state = State::load(&tx)?;
    if by_user {
        state.user_wrote(manager);
        state.user_wrote(&sender);
    }
    let outcome = state.reserve(&sender, manager, pair_limit, now);
    if state.dirty {
        state.save(&tx, now)?;
    }
    tx.commit()?;
    Ok(outcome.map(|()| Reservation { sender, manager: manager.to_owned(), at: now }))
}

/// Gives a reservation back: the message did not go.
pub(super) fn release(db: &mut Connection, held: &Reservation, now: i64) -> Result<(), rusqlite::Error> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut state = State::load(&tx)?;
    if let Some(list) = state.sends.get_mut(&held.sender) {
        if let Some(at) = list.iter().rposition(|t| *t == held.at) {
            list.remove(at);
        }
    }
    let key = pair_key(&held.sender, &held.manager);
    let left = (state.pairs.get(&key).copied().unwrap_or(1) - 1).max(0);
    state.pairs.insert(key, left);
    state.save(&tx, now)?;
    tx.commit()
}

/// Resolves a chat's current provider id (`resolveMigratedSession`) while propagating SQLite errors.
fn resolve_live_id(c: &Connection, id: &str) -> rusqlite::Result<String> {
    for (table, column) in crate::basic::sessions::PROVIDER_ID_MAPS {
        if let Some(mapped) = c
            .query_row(
                &format!("SELECT {column} FROM {table} WHERE id=?1 AND {column} IS NOT NULL"),
                [id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            return Ok(mapped);
        }
    }
    Ok(id.to_owned())
}

/// The user wrote in one of `session_ids`: when any of them names a project's manager chat
/// (directly or via a migrated provider id), restarts that project's pair count and lifts its
/// wake-budget pause inside one `BEGIN IMMEDIATE` transaction.
pub(crate) fn user_wrote_to_manager(
    db: &mut Connection,
    session_ids: &[&str],
    now: i64,
) -> rusqlite::Result<bool> {
    if !session_ids.iter().any(|s| !s.is_empty()) {
        return Ok(false);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut candidate_ids: Vec<String> = Vec::new();
    for &sid in session_ids {
        if sid.is_empty() {
            continue;
        }
        if !candidate_ids.iter().any(|x| x == sid) {
            candidate_ids.push(sid.to_owned());
        }
        let live = resolve_live_id(&tx, sid)?;
        if !candidate_ids.iter().any(|x| x == &live) {
            candidate_ids.push(live);
        }
    }
    let managers: Vec<(String, String)> = {
        let mut st = tx.prepare("SELECT project_key, session_id FROM manager_chats")?;
        let rows = st
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let mut matched: Vec<(String, String, String)> = Vec::new();
    for (project_key, manager_sid) in managers {
        let manager_live = resolve_live_id(&tx, &manager_sid)?;
        if candidate_ids.iter().any(|x| x == &manager_sid || x == &manager_live) {
            matched.push((project_key, manager_sid, manager_live));
        }
    }
    if matched.is_empty() {
        return Ok(false);
    }
    let mut state = State::load(&tx)?;
    for (project_key, manager_sid, manager_live) in &matched {
        state.user_wrote(manager_sid);
        if manager_live != manager_sid {
            state.user_wrote(manager_live);
        }
        for id in &candidate_ids {
            state.user_wrote(id);
        }
        state.user_wrote(&sender(project_key));
    }
    let changed = state.dirty;
    if changed {
        state.save(&tx, now)?;
    }
    tx.commit()?;
    Ok(changed)
}

/// Synchronous server hook matching TS `userWroteToManager`: called when the user sends a
/// WS/Telegram message in a manager chat or replies to a card forwarded to a manager chat.
pub(crate) fn on_user_wrote(s: &crate::Server, session_ids: &[&str]) {
    let mut db = match crate::storage::open_known(&s.home, Some(s.db_id)) {
        Ok(db) => db,
        Err(err) => {
            eprintln!("[tasks] wake budget open DB failed: {err}");
            return;
        }
    };
    let now = jiff::Timestamp::now().as_millisecond();
    if let Err(err) = user_wrote_to_manager(&mut db, session_ids, now) {
        eprintln!("[tasks] wake budget user_wrote_to_manager failed: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute("CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT NOT NULL)", []).unwrap();
        db
    }

    fn stored(db: &Connection) -> Value {
        serde_json::from_str(&db.query_row("SELECT value FROM settings WHERE key=?", [ROW], |r| r.get::<_, String>(0)).unwrap()).unwrap()
    }

    #[test]
    fn six_an_hour_then_a_pause_that_the_next_user_request_lifts_but_the_count_still_refuses() {
        let mut db = scratch();
        let t0 = 1_000_000_000_000;
        for i in 0..6 {
            assert!(reserve(&mut db, "/p", "m1", true, 20, t0 + i).unwrap().is_ok(), "{i}");
        }
        let refused = reserve(&mut db, "/p", "m1", true, 20, t0 + 10).unwrap().err().unwrap();
        assert_eq!(refused, "Refused: PPM Assistant has used its 6 messages an hour on its own and is paused until the user replies. Tell the user what you wanted to ask.");
        assert_eq!(stored(&db)["paused"], json!(["ppm-tasks:/p"]));
        // The user asks again: the pause lifts, the hour's six sends still count, so it pauses again.
        assert!(reserve(&mut db, "/p", "m1", true, 20, t0 + 11).unwrap().is_err());
        // Another project has its own count.
        assert!(reserve(&mut db, "/q", "m2", true, 20, t0 + 12).unwrap().is_ok());
        // An hour later the sends have aged out.
        assert!(reserve(&mut db, "/p", "m1", true, 20, t0 + HOUR + 5).unwrap().is_ok());
    }

    #[test]
    fn an_unattended_caller_is_paused_until_someone_is_present() {
        let mut db = scratch();
        let t0 = 5_000_000_000_000;
        for i in 0..6 {
            reserve(&mut db, "/p", "m1", false, 20, t0 + i).unwrap().unwrap_or_else(|e| panic!("{e}"));
        }
        assert!(reserve(&mut db, "/p", "m1", false, 20, t0 + 9).unwrap().is_err());
        let again = reserve(&mut db, "/p", "m1", false, 20, t0 + HOUR + 9).unwrap().err().unwrap();
        assert!(again.starts_with("Refused: PPM Assistant has paused messaging manager chats"), "{again}");
        assert!(reserve(&mut db, "/p", "m1", true, 20, t0 + HOUR + 10).unwrap().is_ok());
    }

    #[test]
    fn a_released_wake_is_given_back_and_the_pair_limit_pauses() {
        let mut db = scratch();
        let held = reserve(&mut db, "/p", "m1", false, 2, 100).unwrap().unwrap();
        assert_eq!(stored(&db)["sends"]["ppm-tasks:/p"], json!([100]));
        assert_eq!(stored(&db)["pairs"]["ppm-tasks:/p m1"], 1);
        release(&mut db, &held, 101).unwrap();
        assert_eq!(stored(&db)["sends"], json!({}));
        assert_eq!(stored(&db)["pairs"], json!({}));
        reserve(&mut db, "/p", "m1", false, 2, 200).unwrap().unwrap();
        reserve(&mut db, "/p", "m1", false, 2, 201).unwrap().unwrap();
        let refused = reserve(&mut db, "/p", "m1", false, 2, 202).unwrap().err().unwrap();
        assert!(refused.contains("the limit of messages to one manager chat"), "{refused}");
        // A user request restarts the pair count.
        assert!(reserve(&mut db, "/p", "m1", true, 2, 203).unwrap().is_ok());
    }

    #[test]
    fn a_refusal_that_changed_nothing_writes_nothing() {
        let mut db = scratch();
        reserve(&mut db, "/p", "m1", false, 20, 1).unwrap().unwrap();
        db.execute("UPDATE settings SET value=json_set(value,'$.paused',json('[\"ppm-tasks:/p\"]')) WHERE key=?", [ROW]).unwrap();
        let before = stored(&db);
        assert!(reserve(&mut db, "/p", "m1", false, 20, 2).unwrap().is_err());
        assert_eq!(stored(&db), before);
    }

    #[test]
    fn the_pair_limit_is_rounded_and_held_to_one_through_two_hundred() {
        assert_eq!(pair_limit(&json!({})), 20);
        assert_eq!(pair_limit(&json!({"session_collab":{"maxAutoMessagesPerPair":0}})), 1);
        assert_eq!(pair_limit(&json!({"session_collab":{"maxAutoMessagesPerPair":2.5}})), 3);
        assert_eq!(pair_limit(&json!({"session_collab":{"maxAutoMessagesPerPair":900}})), 200);
        assert_eq!(pair_limit(&json!({"session_collab":{"maxAutoMessagesPerPair":"5"}})), 20);
    }

    #[test]
    fn user_wrote_to_manager_lifts_pause_and_pairs_for_direct_and_migrated_manager_only() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = crate::storage::open(dir.path()).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('p','/p',0),('q','/q',1)", [])
            .unwrap();
        db.execute(
            "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at)
             VALUES('/p','/p','m-direct','claude','user',1),('/q','/q','orig-codex','codex','user',1)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO chat_sessions(id,project,title,created) VALUES('orig-codex','q','Codex Mgr','2026-12-02T00:00:00.000Z')",
            [],
        )
        .unwrap();
        db.execute("INSERT INTO codex_sessions(id,thread_id) VALUES('orig-codex','thread-codex')", [])
            .unwrap();

        let t0 = 9_000_000_000_000;
        for i in 0..2 {
            reserve(&mut db, "/p", "m-direct", false, 2, t0 + i).unwrap().unwrap();
            reserve(&mut db, "/q", "thread-codex", false, 2, t0 + i).unwrap().unwrap();
        }
        assert!(reserve(&mut db, "/p", "m-direct", false, 2, t0 + 10).unwrap().is_err());
        assert!(reserve(&mut db, "/q", "thread-codex", false, 2, t0 + 11).unwrap().is_err());
        assert_eq!(stored(&db)["paused"], json!(["ppm-tasks:/p", "ppm-tasks:/q"]));

        // Non-manager chat leaves both pauses intact.
        assert!(!user_wrote_to_manager(&mut db, &["ordinary-chat"], t0 + 12).unwrap());
        assert_eq!(stored(&db)["paused"], json!(["ppm-tasks:/p", "ppm-tasks:/q"]));

        // Writing in direct manager lifts only /p and clears its pair count.
        assert!(user_wrote_to_manager(&mut db, &["m-direct"], t0 + 13).unwrap());
        let after_p = stored(&db);
        assert_eq!(after_p["paused"], json!(["ppm-tasks:/q"]));
        assert!(after_p["pairs"].get("ppm-tasks:/p m-direct").is_none());
        assert_eq!(after_p["pairs"]["ppm-tasks:/q thread-codex"], 2);
        // Unattended wake for /p now succeeds again (hourly count still 2 < 6).
        assert!(reserve(&mut db, "/p", "m-direct", false, 2, t0 + 14).unwrap().is_ok());

        // Writing by migrated Codex thread id resolves manager_chats row stored under orig-codex.
        assert!(user_wrote_to_manager(&mut db, &["thread-codex"], t0 + 15).unwrap());
        let after_q = stored(&db);
        assert_eq!(after_q["paused"], json!([]));
        assert!(after_q["pairs"].get("ppm-tasks:/q thread-codex").is_none());
        assert!(reserve(&mut db, "/q", "thread-codex", false, 2, t0 + 16).unwrap().is_ok());

        // Writing again clears the new pair count from t0 + 14; a subsequent write with nothing to clear is a no-op.
        assert!(user_wrote_to_manager(&mut db, &["m-direct"], t0 + 17).unwrap());
        assert!(!user_wrote_to_manager(&mut db, &["m-direct"], t0 + 18).unwrap());
    }

    #[test]
    fn user_wrote_to_manager_propagates_db_errors() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = crate::storage::open(dir.path()).unwrap();
        db.execute_batch("DROP TABLE manager_chats;").unwrap();
        let err = user_wrote_to_manager(&mut db, &["m1"], 100).unwrap_err();
        assert!(err.to_string().contains("manager_chats"), "unexpected error: {err}");

        let dir2 = tempfile::tempdir().unwrap();
        let mut db2 = crate::storage::open(dir2.path()).unwrap();
        db2.execute_batch("DROP TABLE codex_sessions;").unwrap();
        let err2 = user_wrote_to_manager(&mut db2, &["m1"], 100).unwrap_err();
        assert!(err2.to_string().contains("codex_sessions"), "unexpected error: {err2}");
    }
}
