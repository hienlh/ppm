//! Session schedules: one prompt delivered into an existing chat on a cron. What makes one valid
//! (`session-schedule-input.ts`), which chat it may go into (`session-schedule-target.ts`), how it is
//! saved and edited (`session-schedule-save.ts`) and how it follows its chat (`-lifecycle.ts`).
//! One set of rules for every door, so a schedule one accepts is never one another would refuse.
use super::{cron, definition::{len16, NAME_MAX, PROMPT_MAX}, edit, owner::chat_id, store, view};
use rusqlite::{types::Value as Sql, Connection, OptionalExtension};
use serde_json::{Map, Value};

/// Schedules one chat may have.
pub const MAX_PER_CHAT: i64 = 20;
const DERIVED_NAME_CHARS: usize = 60;
const RUN_TEXT_MAX: usize = 200;
const DEFAULT_TIMEOUT_MS: i64 = 1_800_000;

pub enum Error {
    /// A body the route refuses, every problem listed.
    Edit(Vec<String>),
    /// A chat that cannot take the schedule (`invalid_target`, 400), has too many (`limit`, 409) or no schedule (`not_found`, 404).
    Refused { code: &'static str, message: String },
}
fn edit_error(message: impl Into<String>) -> Error {
    Error::Edit(vec![message.into()])
}
impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Edit(vec![e.to_string()])
    }
}

/// What JavaScript's `\s` matches (and `trim` removes).
fn js_space(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

/// `\s` plus the control characters the run block never carries.
fn run_space(c: char) -> bool {
    js_space(c) || (c as u32) <= 0x1f || c as u32 == 0x7f
}

/// `String.prototype.trim`.
fn js_trim(s: &str) -> &str {
    s.trim_matches(js_space)
}

/// `normalizeScheduleRunText`: one line, single spaces, at most `max` characters.
pub fn normalize_run_text(text: &str, max: usize) -> String {
    let mut out = String::new();
    let mut in_run = false;
    for c in text.chars() {
        if run_space(c) {
            if !in_run {
                out.push(' ');
            }
            in_run = true;
        } else {
            out.push(c);
            in_run = false;
        }
    }
    js_trim(&js_trim(&out).chars().take(max).collect::<String>()).to_owned()
}

fn name_from_prompt(prompt: &str) -> String {
    let trimmed = js_trim(prompt);
    let first = trimmed.split_once('\n').map_or(trimmed, |(a, _)| a.strip_suffix('\r').unwrap_or(a));
    let line = normalize_run_text(first, RUN_TEXT_MAX);
    let units: Vec<u16> = line.encode_utf16().collect();
    if units.len() > DERIVED_NAME_CHARS {
        format!("{}…", String::from_utf16_lossy(&units[..DERIVED_NAME_CHARS - 1]))
    } else {
        line
    }
}

pub struct Input {
    pub target: String,
    pub name: String,
    pub prompt: String,
    pub cron: String,
    pub timezone: Option<String>,
    pub recurring: bool,
}

/// The fields as a body gave them: `None` is JavaScript's `undefined`, `Some(Null)` its `null`.
pub struct Raw<'a> {
    pub target: Option<&'a Value>,
    pub name: Option<&'a Value>,
    pub prompt: Option<&'a Value>,
    pub cron: Option<&'a Value>,
    pub timezone: Option<&'a Value>,
    pub recurring: Option<&'a Value>,
}

/// `validateSessionScheduleInput`: every problem is listed, one sentence each.
pub fn validate(raw: &Raw) -> Result<Input, Vec<String>> {
    let mut errors = Vec::new();
    if !raw.target.and_then(Value::as_str).is_some_and(chat_id) {
        errors.push("targetSessionId must be the id of an existing chat".to_owned());
    }
    match raw.prompt.and_then(Value::as_str) {
        Some(p) if !js_trim(p).is_empty() => {
            if len16(p) > PROMPT_MAX {
                errors.push(format!("The prompt is longer than {PROMPT_MAX} characters"));
            }
        }
        _ => errors.push("A session schedule needs a prompt".to_owned()),
    }
    if let Some(n) = raw.name.filter(|n| !n.is_null()) {
        if !n.as_str().is_some_and(|n| len16(n) <= NAME_MAX) {
            errors.push(format!("name must be text of at most {NAME_MAX} characters"));
        }
    }
    if raw.recurring.is_some_and(|r| !r.is_boolean()) {
        errors.push("recurring must be true or false".to_owned());
    }
    let zone_problem = edit::zone_problem(raw.timezone);
    let zone = if zone_problem.is_some() { None } else { raw.timezone.and_then(Value::as_str).filter(|z| !z.is_empty()) };
    if let Some(p) = &zone_problem {
        errors.push(p.clone());
    }
    match raw.cron.and_then(Value::as_str).filter(|c| !js_trim(c).is_empty()) {
        None => errors.push("A session schedule needs a cron expression".to_owned()),
        Some(c) => {
            if let Some(p) = cron::problem(js_trim(c), "session", zone) {
                errors.push(p);
            }
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    let prompt = raw.prompt.and_then(Value::as_str).unwrap_or("").to_owned();
    let given = raw.name.and_then(Value::as_str).map(|n| normalize_run_text(n, RUN_TEXT_MAX)).unwrap_or_default();
    Ok(Input {
        target: raw.target.and_then(Value::as_str).unwrap_or("").to_owned(),
        name: if given.is_empty() { name_from_prompt(&prompt) } else { given },
        cron: js_trim(raw.cron.and_then(Value::as_str).unwrap_or("")).split(js_space).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" "),
        timezone: edit::canonical_zone(raw.timezone),
        recurring: raw.recurring != Some(&Value::Bool(false)),
        prompt,
    })
}

pub struct Target {
    pub session_id: String,
    pub project_name: String,
    pub project_path: String,
    pub provider: String,
}

/// The providers a schedule can run a prompt on (TS `SCHEDULE_PROVIDERS`).
const SCHEDULE_PROVIDERS: [&str; 2] = ["claude", "codex"];

/// `resolveScheduleTarget`: the chat a schedule aimed at `session` runs in now, or why it cannot run there.
pub fn resolve_target(db: &Connection, session: &str) -> Result<Target, String> {
    if !chat_id(session) {
        return Err("That is not a chat id.".into());
    }
    let id: String = db.query_row("SELECT id FROM codex_sessions WHERE thread_id=?", [session], |r| r.get(0)).optional().map_err(|e| e.to_string())?.unwrap_or_else(|| session.to_owned());
    let is_assistant: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM assistant_sessions WHERE id=?1 OR id=?2)",
            rusqlite::params![&id, session],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if is_assistant {
        return Err("A PPM Assistant chat does not take scheduled prompts.".into());
    }
    let row: Option<(String, Option<String>)> = db
        .query_row("SELECT s.project, p.path FROM chat_sessions s LEFT JOIN projects p ON p.name=s.project WHERE s.id=?1 AND s.id NOT IN (SELECT id FROM internal_chats)", [&id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()
        .map_err(|e| e.to_string())?;
    if row.as_ref().is_some_and(|(p, _)| p == "__assistant__") {
        return Err("A PPM Assistant chat does not take scheduled prompts.".into());
    }
    let design: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM session_designs WHERE session_id=?)", [&id], |r| r.get(0)).map_err(|e| e.to_string())?;
    if design {
        return Err("A design session does not take scheduled prompts.".into());
    }
    let Some((project, path)) = row else { return Err("The chat this schedule runs in no longer exists.".into()) };
    let Some(path) = path else { return Err("The chat's project is no longer registered in PPM.".into()) };
    let provider = crate::basic::sessions::known_provider(&crate::basic::sessions::recorded_provider(db, &id).map_err(|e| e.to_string())?);
    if !SCHEDULE_PROVIDERS.contains(&provider) {
        return Err("The chat runs on a provider schedules cannot reach.".into());
    }
    let current_id: String = if provider == "codex" { // provider-lint: allow(TS session-schedule-target.ts:21 SCHEDULE_PROVIDERS is claude and codex, and only a Codex chat goes by a thread id)
        db.query_row(
            "SELECT thread_id FROM codex_sessions WHERE id=? AND thread_id IS NOT NULL AND thread_id <> ''",
            [&id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?
        .unwrap_or_else(|| id.clone())
    } else {
        id
    };
    Ok(Target { session_id: current_id, project_name: project, project_path: path, provider: provider.into() })
}

fn count_for(db: &Connection, session: &str) -> rusqlite::Result<i64> {
    let mut total = 0;
    for id in view::chat_ids(db, session)? {
        total += db.query_row("SELECT COUNT(*) FROM schedules WHERE kind='session' AND target_session_id=?", [id], |r| r.get::<_, i64>(0))?;
    }
    Ok(total)
}

/// `assertCanAddSessionSchedule`: an ordinary chat of a registered project with fewer than the limit.
pub fn assert_can_add(db: &Connection, session: &str) -> Result<Target, Error> {
    let target = resolve_target(db, session).map_err(|message| Error::Refused { code: "invalid_target", message })?;
    if count_for(db, &target.session_id)? >= MAX_PER_CHAT {
        return Err(Error::Refused { code: "limit", message: format!("A chat may have at most {MAX_PER_CHAT} schedules; delete one first.") });
    }
    Ok(target)
}

fn next_fire(cron_expr: &str, zone: Option<&str>, from: chrono::DateTime<chrono::Utc>) -> Option<String> {
    cron::next_fire_at(cron_expr, zone, from).ok().flatten()
}

/// `createSessionSchedule`: the id of the schedule saved from a route-spelled body.
pub fn create(db: &Connection, body: &Map<String, Value>) -> Result<i64, Error> {
    let input = validate(&Raw {
        target: body.get("target_session_id"),
        name: body.get("name"),
        prompt: body.get("prompt"),
        cron: body.get("cron_expr"),
        timezone: body.get("timezone"),
        recurring: body.get("recurring"),
    })
    .map_err(Error::Edit)?;
    if body.get("enabled").is_some_and(|e| !e.is_boolean()) {
        return Err(edit_error("enabled must be true or false"));
    }
    // Checked last: a body with bad fields is answered with all of them before the chat is looked at.
    let target = assert_can_add(db, &input.target)?;
    // The task it reminds about, which then owns it: an open task of the chat's own project only.
    let task_ref = body.get("task_id").filter(|t| !t.is_null()).or_else(|| body.get("task")).filter(|t| !t.is_null());
    let task_id = match task_ref {
        None => None,
        Some(reference) => Some(super::task_reminder::resolve_linkable(db, reference, &target.project_path)?.map_err(edit_error)?),
    };
    let creator = match body.get("created_by_session_id").filter(|v| !v.is_null()) {
        None => None,
        Some(Value::String(v)) if chat_id(v) => Some(v.as_str()),
        Some(_) => return Err(edit_error("created_by_session_id must be a chat id")),
    };
    let next = next_fire(&input.cron, input.timezone.as_deref(), chrono::Utc::now());
    db.execute(
        "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,timeout_ms,enabled,next_fire_at,kind,timezone,recurring,target_session_id,created_by_session_id,task_id) VALUES(?,?,?,?,?,?,?,?,'session',?,?,?,?,?)",
        rusqlite::params![input.name, input.cron, target.provider, target.project_path, input.prompt, DEFAULT_TIMEOUT_MS, body.get("enabled") != Some(&Value::Bool(false)), next, input.timezone, input.recurring, target.session_id, creator, task_id],
    )?;
    Ok(db.last_insert_rowid())
}

/// `resumeSessionSchedule`: a paused schedule turned back on, refused while its chat still cannot take it.
fn resume(db: &Connection, id: i64) -> Result<(), Error> {
    let Some(schedule) = store::get(db, id)?.filter(|s| s["kind"] == "session") else {
        return Err(Error::Refused { code: "not_found", message: "No session schedule with that id.".into() });
    };
    let target = resolve_target(db, schedule["target_session_id"].as_str().unwrap_or("")).map_err(|message| Error::Refused { code: "invalid_target", message })?;
    if Some(target.session_id.as_str()) != schedule["target_session_id"].as_str() {
        retarget(db, schedule["target_session_id"].as_str().unwrap_or(""), &target.session_id)?;
    }
    let now = chrono::Utc::now();
    let next = if schedule["recurring"].as_i64() == Some(1) || !schedule["next_fire_at"].is_null() {
        next_fire(schedule["cron_expr"].as_str().unwrap_or(""), schedule["timezone"].as_str(), now)
    } else {
        // A one-shot whose single fire came due and was given up fires once, now.
        Some(cron::to_iso(now))
    };
    db.execute("UPDATE schedules SET pending_since=NULL, updated_at=datetime('now') WHERE id=?", [id])?;
    db.execute("UPDATE schedules SET paused_reason=NULL, next_fire_at=?, updated_at=datetime('now') WHERE id=?", rusqlite::params![next, id])?;
    Ok(())
}

/// `retargetSessionSchedules`: follow a chat whose id changed; how many schedules moved.
pub fn retarget(db: &Connection, old: &str, new: &str) -> rusqlite::Result<usize> {
    if old == new {
        return Ok(0);
    }
    db.execute("UPDATE schedules SET target_session_id=?, updated_at=datetime('now') WHERE kind='session' AND target_session_id=?", rusqlite::params![new, old])
}

/// `patchSessionSchedule`: a PATCH body applied; whether a fire the chip paused is to go now.
pub fn patch(db: &Connection, current: &Value, body: &Map<String, Value>) -> Result<bool, Error> {
    let id = current["id"].as_i64().unwrap_or(0);
    let mut problems = Vec::new();
    if body.get("kind").is_some_and(|k| *k != current["kind"]) {
        problems.push("A schedule's kind cannot change; create a new schedule instead".to_owned());
    }
    if body.get("target_session_id").is_some_and(|t| *t != current["target_session_id"]) {
        problems.push("A session schedule's chat cannot change; create a schedule in the other chat instead".to_owned());
    }
    if body.get("enabled").is_some_and(|e| !e.is_boolean()) {
        problems.push("enabled must be true or false".to_owned());
    }
    let (cur_recurring, cur_enabled) = (Value::Bool(current["recurring"].as_i64() == Some(1)), current["enabled"].as_i64() == Some(1));
    let pick = |key: &str, column: &str| body.get(key).cloned().unwrap_or_else(|| current[column].clone());
    let (name, prompt, cron_value, zone, recurring) = (pick("name", "name"), pick("prompt", "prompt"), pick("cron_expr", "cron_expr"), pick("timezone", "timezone"), body.get("recurring").cloned().unwrap_or(cur_recurring));
    let target = current["target_session_id"].clone();
    let checked = validate(&Raw { target: Some(&target), name: Some(&name), prompt: Some(&prompt), cron: Some(&cron_value), timezone: Some(&zone), recurring: Some(&recurring) });
    let input = match checked {
        Ok(i) if problems.is_empty() => i,
        Ok(_) => return Err(Error::Edit(problems)),
        Err(e) => {
            problems.extend(e);
            return Err(Error::Edit(problems));
        }
    };
    let mut changes: Vec<(&str, Sql)> = Vec::new();
    let text = |s: &str| Sql::Text(s.to_owned());
    if body.contains_key("name") {
        changes.push(("name", text(&input.name)));
    }
    if body.contains_key("prompt") {
        changes.push(("prompt", text(&input.prompt)));
    }
    if body.contains_key("cron_expr") {
        changes.push(("cron_expr", text(&input.cron)));
    }
    if body.contains_key("timezone") {
        changes.push(("timezone", input.timezone.as_deref().map_or(Sql::Null, text)));
    }
    if body.contains_key("recurring") {
        changes.push(("recurring", Sql::Integer(input.recurring as i64)));
    }
    let enabling = body.get("enabled") == Some(&Value::Bool(true)) && !cur_enabled;
    if let Some(e) = body.get("enabled").and_then(Value::as_bool) {
        changes.push(("enabled", Sql::Integer(e as i64)));
    }
    let retimed = ["cron_expr", "timezone", "recurring"].iter().any(|k| body.contains_key(*k));
    if retimed || enabling {
        changes.push(("next_fire_at", next_fire(&input.cron, input.timezone.as_deref(), chrono::Utc::now()).map_or(Sql::Null, Sql::Text)));
    }
    // Turned on while paused: resumed first, so a chat that still cannot take it leaves it unchanged.
    if body.get("enabled") == Some(&Value::Bool(true)) && !current["paused_reason"].is_null() {
        resume(db, id)?;
    }
    store::update(db, id, &changes)?;
    let saved = store::get(db, id)?.unwrap();
    Ok(enabling && !saved["pending_since"].is_null() && saved["paused_reason"].is_null())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_target_refuses_assistant_sessions_and_unsupported_providers() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open(dir.path()).unwrap();
        let proj = dir.path().to_string_lossy().into_owned();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [&proj]).unwrap();

        let asst_claude = "00000000-0000-4000-8000-00000000a001";
        let asst_codex_orig = "00000000-0000-4000-8000-00000000a002";
        let asst_codex_thread = "00000000-0000-4000-8000-00000000a003";
        db.execute(
            "INSERT INTO assistant_sessions(id,provider,title,created) VALUES(?1,'claude','Desk','2026-12-02T00:00:00.000Z')",
            [asst_claude],
        )
        .unwrap();
        db.execute(
            "INSERT INTO assistant_sessions(id,provider,title,created) VALUES(?1,'codex','Codex Desk','2026-12-02T00:00:00.000Z')",
            [asst_codex_orig],
        )
        .unwrap();
        db.execute(
            "INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo','Codex helper','2026-12-02T00:00:00.000Z')",
            [asst_codex_orig],
        )
        .unwrap();
        db.execute(
            "INSERT INTO codex_sessions(id,thread_id) VALUES(?1,?2)",
            rusqlite::params![asst_codex_orig, asst_codex_thread],
        )
        .unwrap();

        for id in [asst_claude, asst_codex_orig, asst_codex_thread] {
            assert_eq!(
                resolve_target(&db, id).err().as_deref(),
                Some("A PPM Assistant chat does not take scheduled prompts."),
                "assistant session {id}"
            );
        }

        let agy = "00000000-0000-4000-8000-00000000b001";
        db.execute(
            "INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo','Agy chat','2026-12-02T00:00:00.000Z')",
            [agy],
        )
        .unwrap();
        db.execute(
            "INSERT INTO other_chat_providers(id,provider) VALUES(?1,'antigravity')",
            [agy],
        )
        .unwrap();
        assert_eq!(
            resolve_target(&db, agy).err().as_deref(),
            Some("The chat runs on a provider schedules cannot reach.")
        );

        let ok_chat = "00000000-0000-4000-8000-00000000c001";
        db.execute(
            "INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo','Normal','2026-12-02T00:00:00.000Z')",
            [ok_chat],
        )
        .unwrap();
        let target = resolve_target(&db, ok_chat).unwrap();
        assert_eq!(target.session_id, ok_chat);
        assert_eq!(target.project_name, "demo");
        assert_eq!(target.provider, "claude");
    }

    #[test]
    fn turning_on_a_schedule_ppm_paused_resumes_it_though_its_switch_is_already_on() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open(dir.path()).unwrap();
        let proj = dir.path().to_string_lossy().into_owned();
        let chat = "00000000-0000-4000-8000-00000000e001";
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [&proj]).unwrap();
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo','Chat','2026-12-02T00:00:00.000Z')", [chat]).unwrap();
        db.execute(
            "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,kind,target_session_id,enabled,recurring,paused_reason,next_fire_at)
             VALUES('digest','0 9 * * *','claude',?1,'ping','session',?2,1,1,'Its turn failed: the provider crashed. Schedules in this chat failed 4 times in a row.',NULL)",
            rusqlite::params![proj, chat],
        )
        .unwrap();
        let id = db.last_insert_rowid();
        let current = store::get(&db, id).unwrap().unwrap();
        let mut body = Map::new();
        body.insert("enabled".into(), Value::Bool(true));
        assert!(patch(&db, &current, &body).is_ok(), "turning it on is accepted");
        let after = store::get(&db, id).unwrap().unwrap();
        assert!(after["paused_reason"].is_null(), "{after}");
        assert!(!after["next_fire_at"].is_null(), "it has a next fire again: {after}");
        assert_eq!(after["enabled"], 1);
    }

    #[test]
    fn resolve_target_propagates_classification_db_errors() {
        let ok_chat = "00000000-0000-4000-8000-00000000d001";

        let dir1 = tempfile::tempdir().unwrap();
        let db1 = crate::storage::open(dir1.path()).unwrap();
        let proj1 = dir1.path().to_string_lossy().into_owned();
        db1.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [&proj1]).unwrap();
        db1.execute(
            "INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo','Normal','2026-12-02T00:00:00.000Z')",
            [ok_chat],
        )
        .unwrap();
        db1.execute_batch("DROP TABLE assistant_sessions;").unwrap();
        let err1 = resolve_target(&db1, ok_chat).err().expect("assistant_sessions error must propagate");
        assert!(err1.contains("assistant_sessions"), "unexpected error: {err1}");

        let dir2 = tempfile::tempdir().unwrap();
        let db2 = crate::storage::open(dir2.path()).unwrap();
        let proj2 = dir2.path().to_string_lossy().into_owned();
        db2.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [&proj2]).unwrap();
        db2.execute(
            "INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo','Normal','2026-12-02T00:00:00.000Z')",
            [ok_chat],
        )
        .unwrap();
        db2.execute_batch("DROP TABLE other_chat_providers;").unwrap();
        let err2 = resolve_target(&db2, ok_chat).err().expect("other_chat_providers error must propagate");
        assert!(err2.contains("other_chat_providers"), "unexpected error: {err2}");
    }
}
