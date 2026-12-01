//! What POST and PATCH /api/schedules save for a prompt schedule, checked by the rules the
//! reference applies (`scheduler-edit.ts`, `schedule-definition.ts`), with JavaScript's reading of
//! each JSON value: a key sent as `null` is still "defined", `x ?? y` skips null, and string
//! lengths count UTF-16 units.
use super::cron;
use rusqlite::types::Value as Sql;
use serde_json::{Map, Value};

pub type Body = Map<String, Value>;

/// A body the route refuses, every problem in `problems`.
pub struct EditError {
    pub problems: Vec<String>,
    pub status: u16,
}
fn refuse(problems: Vec<String>) -> EditError {
    EditError { problems, status: 400 }
}

const NAME_MAX: usize = 100;
const DESCRIPTION_MAX: usize = 2000;
const PROMPT_MAX: usize = 100_000;
const MIN_TIMEOUT_MS: f64 = 10_000.0;
const MAX_TIMEOUT_MS: f64 = 6.0 * 60.0 * 60_000.0;
pub const DEFAULT_TIMEOUT_MS: i64 = 1_800_000;
const MODES: [&str; 4] = ["default", "acceptEdits", "plan", "bypassPermissions"];

fn len16(s: &str) -> usize {
    s.encode_utf16().count()
}
/// JavaScript truthiness of a JSON value.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}
/// `Number.isInteger`.
fn integer(v: &Value) -> Option<f64> {
    v.as_f64().filter(|f| f.is_finite() && f.fract() == 0.0)
}
/// `body[key] ?? fallback`.
fn or<'a>(body: &'a Body, key: &str, fallback: &'a Value) -> &'a Value {
    body.get(key).filter(|v| !v.is_null()).unwrap_or(fallback)
}

fn name_problems(body: &Body, required: bool) -> Vec<String> {
    let mut problems = Vec::new();
    let name = body.get("name");
    if (required || name.is_some()) && !name.and_then(Value::as_str).is_some_and(|n| !n.trim().is_empty() && len16(n) <= NAME_MAX) {
        problems.push(format!("name must be 1-{NAME_MAX} characters"));
    }
    if let Some(d) = body.get("description") {
        if !d.as_str().is_some_and(|d| len16(d) <= DESCRIPTION_MAX) {
            problems.push(format!("description must be text of at most {DESCRIPTION_MAX} characters"));
        }
    }
    problems
}

/// `timezoneProblem`.
fn zone_problem(zone: Option<&Value>) -> Option<String> {
    match zone {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(Value::String(s)) if jiff::tz::TimeZone::get(s).is_ok() => None,
        _ => Some("timezone must be an IANA time zone such as Europe/London".into()),
    }
}

/// The fields `definitionProblems` reads, in the template's spelling. `None` is JavaScript's `undefined`.
struct Definition {
    kind: Value,
    mode: Value,
    cron: Option<Value>,
    prompt: Value,
    script: Value,
    inputs: Value,
    timeout_ms: Option<Value>,
    max_turns: Option<Value>,
    permission_mode: Option<Value>,
}

fn definition_problems(d: &Definition) -> Vec<String> {
    if d.kind != "prompt" && d.kind != "script" {
        return vec!["kind must be \"prompt\" or \"script\"".into()];
    }
    let kind = d.kind.as_str().unwrap();
    let mut errors = Vec::new();
    if d.mode != "tick" && d.mode != "always-on" {
        errors.push("mode must be \"tick\" or \"always-on\"".into());
    } else if kind == "prompt" && d.mode != "tick" {
        errors.push("A prompt schedule runs on a cron; it cannot be always on".into());
    }
    if d.mode == "tick" {
        match d.cron.as_ref().and_then(Value::as_str).filter(|c| !c.trim().is_empty()) {
            None => errors.push("A tick schedule needs a cron expression".into()),
            Some(c) => errors.extend(cron::problem(c, kind, None)),
        }
    } else if d.mode == "always-on" && d.cron.as_ref().is_some_and(|c| c != "") {
        errors.push("An always-on schedule has no cron expression".into());
    }
    if kind == "prompt" {
        match d.prompt.as_str().filter(|p| !p.trim().is_empty()) {
            None => errors.push("A prompt schedule needs a prompt".into()),
            Some(p) if len16(p) > PROMPT_MAX => errors.push(format!("The prompt is longer than {PROMPT_MAX} characters")),
            _ => {}
        }
        if !d.script.is_null() && d.script != "" {
            errors.push("A prompt schedule has no script".into());
        }
        let inputs = match &d.inputs {
            Value::Array(a) => !a.is_empty(),
            _ => true,
        };
        if inputs {
            errors.push("Only a script schedule has inputs".into());
        }
    }
    if let Some(t) = &d.timeout_ms {
        if d.mode == "always-on" {
            errors.push("An always-on schedule has no run timeout".into());
        } else if !integer(t).is_some_and(|n| (MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS).contains(&n)) {
            errors.push("timeoutMs must be a whole number of milliseconds between 10 seconds and 6 hours".into());
        }
    }
    if let Some(m) = &d.max_turns {
        if !integer(m).is_some_and(|n| n >= 1.0) {
            errors.push("maxTurns must be a whole number of at least 1".into());
        }
    }
    if let Some(p) = &d.permission_mode {
        if !p.as_str().is_some_and(|p| MODES.contains(&p)) {
            errors.push(format!("permissionMode must be one of {}", MODES.join(", ")));
        }
    }
    errors
}

/// A checked prompt schedule, ready to store.
pub struct NewSchedule {
    pub name: String,
    pub description: String,
    pub cron_expr: String,
    pub project_path: String,
    pub prompt: String,
    pub permission_mode: Option<String>,
    pub max_turns: Option<i64>,
    pub timeout_ms: i64,
    pub enabled: bool,
    pub next_fire_at: Option<String>,
}

/// `newScheduleFrom` for a prompt schedule.
pub fn new_schedule(body: &Body) -> Result<NewSchedule, EditError> {
    let (prompt_kind, tick) = (Value::from("prompt"), Value::from("tick"));
    let kind = or(body, "kind", &prompt_kind).clone();
    let mode = or(body, "mode", &tick).clone();
    let mut problems = name_problems(body, true);
    if !body.get("project_path").and_then(Value::as_str).is_some_and(|p| !p.is_empty()) {
        problems.push("project_path is required".into());
    }
    let cron_expr = match body.get("cron_expr").filter(|v| !v.is_null()) {
        Some(c) => Some(c.clone()),
        None if mode == "always-on" => Some(Value::from("")),
        None => None,
    };
    let def = Definition {
        kind: kind.clone(),
        mode: mode.clone(),
        cron: if mode == "always-on" && cron_expr.as_ref().is_some_and(|c| c == "") { None } else { cron_expr.clone() },
        prompt: or(body, "prompt", &Value::from("")).clone(),
        script: or(body, "script", &Value::Null).clone(),
        inputs: or(body, "inputs", &Value::Array(vec![])).clone(),
        timeout_ms: body.get("timeout_ms").cloned(),
        max_turns: body.get("max_turns").filter(|v| !v.is_null()).cloned(),
        permission_mode: body.get("permission_mode").cloned(),
    };
    problems.extend(definition_problems(&def));
    if let Some(p) = zone_problem(body.get("timezone")) {
        problems.push(p);
    } else if body.get("timezone").is_some_and(truthy) && kind != "script" {
        problems.push("Only a script or session schedule has a time zone".into());
    }
    if !problems.is_empty() {
        return Err(refuse(problems));
    }
    // A prompt schedule declares no inputs, so any key in either patch names none.
    let mut unknown = Vec::new();
    let none = Value::Object(Map::new());
    for key in ["inputValues", "secrets"] {
        let Some(patch) = or(body, key, &none).as_object() else {
            return Err(refuse(vec![format!("{key} must be an object")]));
        };
        unknown.extend(patch.keys().map(|k| format!("No input named \"{k}\"")));
    }
    if !unknown.is_empty() {
        return Err(refuse(unknown));
    }
    let cron_expr = def.cron.as_ref().and_then(Value::as_str).unwrap_or("").to_owned();
    let next = cron::next_fire_at(&cron_expr, None, chrono::Utc::now()).map_err(|e| refuse(vec![e]))?;
    Ok(NewSchedule {
        name: body["name"].as_str().unwrap().trim().to_owned(),
        description: body.get("description").and_then(Value::as_str).unwrap_or("").to_owned(),
        cron_expr,
        project_path: body["project_path"].as_str().unwrap().to_owned(),
        prompt: def.prompt.as_str().unwrap().to_owned(),
        permission_mode: def.permission_mode.as_ref().and_then(Value::as_str).map(str::to_owned),
        max_turns: def.max_turns.as_ref().and_then(integer).map(|n| n as i64),
        timeout_ms: def.timeout_ms.as_ref().and_then(integer).map_or(DEFAULT_TIMEOUT_MS, |n| n as i64),
        enabled: body.get("enabled") != Some(&Value::Bool(false)),
        next_fire_at: next,
    })
}

const DEFINITION_FIELDS: [&str; 9] = ["kind", "mode", "cron_expr", "prompt", "script", "inputs", "timeout_ms", "max_turns", "permission_mode"];

fn column<'a>(current: &'a Value, key: &str) -> &'a Value {
    &current[key]
}

/// `scheduleChangesFrom` for a prompt schedule: the columns a PATCH changes.
pub fn changes(current: &Value, body: &Body) -> Result<Vec<(&'static str, Sql)>, EditError> {
    let mut problems = name_problems(body, false);
    if body.get("kind").is_some_and(|k| k != column(current, "kind")) {
        problems.push("A schedule's kind cannot change; create a new schedule instead".into());
    }
    if body.get("project_path").is_some_and(|p| !p.as_str().is_some_and(|p| !p.is_empty())) {
        problems.push("project_path is required".into());
    }
    let mode = or(body, "mode", column(current, "mode")).clone();
    let cron_value = match body.get("cron_expr") {
        Some(c) => c.clone(),
        None if mode == "always-on" => Value::from(""),
        None => column(current, "cron_expr").clone(),
    };
    let prompt = or(body, "prompt", column(current, "prompt")).clone();
    let script = body.get("script").cloned().unwrap_or_else(|| column(current, "script").clone());
    let inputs = match body.get("inputs").filter(|v| !v.is_null()) {
        Some(i) => i.clone(),
        None => serde_json::from_str(column(current, "inputs_json").as_str().unwrap_or("[]")).unwrap_or(Value::Array(vec![])),
    };
    let timeout = match body.get("timeout_ms") {
        Some(t) => Some(t.clone()),
        None if mode == "tick" => Some(column(current, "timeout_ms").clone()),
        None => None,
    };
    let max_turns = match body.get("max_turns") {
        Some(m) => Some(m.clone()),
        None => Some(column(current, "max_turns").clone()),
    }
    .filter(|v| !v.is_null());
    let permission = or(body, "permission_mode", column(current, "permission_mode")).clone();
    let def = Definition {
        kind: column(current, "kind").clone(),
        mode: mode.clone(),
        cron: if mode == "always-on" && cron_value == "" { None } else { Some(cron_value.clone()) },
        prompt: prompt.clone(),
        script,
        inputs,
        timeout_ms: timeout.clone(),
        max_turns: max_turns.clone(),
        permission_mode: Some(permission.clone()),
    };
    let defining = DEFINITION_FIELDS.iter().any(|f| body.contains_key(*f));
    if defining {
        problems.extend(definition_problems(&def));
    }
    if !problems.is_empty() {
        return Err(refuse(problems));
    }
    let mut out: Vec<(&'static str, Sql)> = Vec::new();
    for key in ["name", "description", "project_path"] {
        if let Some(v) = body.get(key) {
            let text = v.as_str().unwrap_or("");
            out.push((key, Sql::Text(if key == "name" { text.trim().to_owned() } else { text.to_owned() })));
        }
    }
    if defining {
        out.push(("mode", Sql::Text(mode.as_str().unwrap_or("tick").to_owned())));
        out.push(("cron_expr", Sql::Text(cron_value.as_str().unwrap_or("").to_owned())));
        out.push(("prompt", Sql::Text(prompt.as_str().unwrap_or("").to_owned())));
        out.push(("script", Sql::Null));
        out.push(("permission_mode", Sql::Text(permission.as_str().unwrap_or("").to_owned())));
        out.push(("max_turns", max_turns.as_ref().and_then(integer).map_or(Sql::Null, |n| Sql::Integer(n as i64))));
        out.push(("timeout_ms", Sql::Integer(timeout.as_ref().and_then(integer).map_or_else(|| column(current, "timeout_ms").as_i64().unwrap_or(DEFAULT_TIMEOUT_MS), |n| n as i64))));
    }
    let enabling = body.get("enabled").is_some_and(truthy) && column(current, "enabled").as_i64() == Some(0);
    if let Some(e) = body.get("enabled") {
        out.push(("enabled", Sql::Integer(truthy(e) as i64)));
    }
    if body.contains_key("cron_expr") || body.contains_key("mode") || enabling {
        let next = cron::next_fire_at(cron_value.as_str().unwrap_or(""), column(current, "timezone").as_str(), chrono::Utc::now()).map_err(|e| refuse(vec![e]))?;
        out.push(("next_fire_at", next.map_or(Sql::Null, Sql::Text)));
    }
    Ok(out)
}
