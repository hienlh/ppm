//! What POST and PATCH /api/schedules save for a prompt or script schedule, checked by the rules the
//! reference applies (`scheduler-edit.ts`, `schedule-definition.ts`), with JavaScript's reading of
//! each JSON value: a key sent as `null` is still "defined", `x ?? y` skips null, and string
//! lengths count UTF-16 units. Input values and secrets are patches: a key sent sets its value, null
//! clears it, a key not sent keeps what is saved.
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

use super::definition::{default_timeout_ms, definition_problems, input_value_problems, integer, len16, missing_required, normalize_inputs, ordered_json, value_fits, Definition, Patch, DESCRIPTION_MAX, NAME_MAX};
use super::secrets;
use std::path::Path;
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
pub(super) fn zone_problem(zone: Option<&Value>) -> Option<String> {
    match zone {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(Value::String(s)) if is_zone(s) => None,
        _ => Some("timezone must be an IANA time zone such as Europe/London".into()),
    }
}

/// `isTimeZone`: whether the runtime knows the zone.
pub fn is_zone(zone: &str) -> bool {
    !zone.is_empty() && zone.len() <= 100 && jiff::tz::TimeZone::get(zone).is_ok()
}

/// `canonicalZone`: the runtime's own spelling of a valid zone (`asia/saigon` → `Asia/Saigon`).
pub fn canonical_zone(zone: Option<&Value>) -> Option<String> {
    let zone = zone?.as_str().filter(|z| !z.is_empty())?;
    jiff::tz::TimeZone::get(zone).ok()?.iana_name().map(str::to_owned)
}

/// Saved or merged input values, in the order the declarations list them.
pub type Ordered = Vec<(String, Value)>;
fn to_map(o: &Ordered) -> Map<String, Value> {
    o.iter().cloned().collect()
}
fn to_json(o: &Ordered) -> String {
    let pairs: Vec<(&str, Value)> = o.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    ordered_json(&pairs)
}
fn same_record(a: &Ordered, b: &Map<String, Value>) -> bool {
    a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|w| super::definition::js_json(w) == super::definition::js_json(v)))
}

/// The normalised declarations as values, and as the text that is stored.
fn normalized(inputs: &Value) -> (Vec<Value>, String) {
    let list = inputs.as_array().cloned().unwrap_or_default();
    let norm = normalize_inputs(&list);
    let values = norm.iter().map(|pairs| Value::Object(pairs.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect())).collect();
    let text = format!("[{}]", norm.iter().map(|p| ordered_json(p)).collect::<Vec<_>>().join(","));
    (values, text)
}

/// Saved values with the body's patches applied, keeping only what the declarations still take.
fn merge_inputs(decls: &[Value], values: &Map<String, Value>, secrets: &Map<String, Value>, body: &Body) -> Result<(Ordered, Ordered), EditError> {
    let none = Value::Object(Map::new());
    let Some(value_patch) = or(body, "inputValues", &none).as_object() else { return Err(refuse(vec!["inputValues must be an object".into()])) };
    let Some(secret_patch) = or(body, "secrets", &none).as_object() else { return Err(refuse(vec!["secrets must be an object".into()])) };
    let problems = input_value_problems(decls, value_patch as &Patch, secret_patch as &Patch);
    if !problems.is_empty() {
        return Err(refuse(problems));
    }
    let (mut out_values, mut out_secrets): (Ordered, Ordered) = (vec![], vec![]);
    for d in decls {
        let key = d["key"].as_str().unwrap_or("");
        let secret = d["type"] == "secret";
        let patch = if secret { secret_patch } else { value_patch };
        let value = match patch.get(key) {
            Some(v) => Some(v),
            None if secret => secrets.get(key),
            None => values.get(key),
        };
        let Some(value) = value.filter(|v| !v.is_null() && value_fits(d["type"].as_str().unwrap_or(""), v)) else { continue };
        if secret { out_secrets.push((key.to_owned(), value.clone())) } else { out_values.push((key.to_owned(), value.clone())) }
    }
    Ok((out_values, out_secrets))
}

fn require_inputs(decls: &[Value], values: &Ordered, secrets: &Ordered) -> Result<(), EditError> {
    let secret_keys: Vec<String> = secrets.iter().map(|(k, _)| k.clone()).collect();
    let missing = missing_required(decls, &to_map(values), &secret_keys);
    if missing.is_empty() { Ok(()) } else { Err(EditError { problems: vec![format!("Fill in {} before turning it on", missing.join(", "))], status: 409 }) }
}

/// A checked schedule, ready to store.
pub struct NewSchedule {
    pub kind: String,
    pub mode: String,
    pub name: String,
    pub description: String,
    pub cron_expr: String,
    pub project_path: String,
    pub prompt: String,
    pub script: Option<String>,
    pub permission_mode: Option<String>,
    pub max_turns: Option<i64>,
    pub timeout_ms: i64,
    pub enabled: bool,
    pub next_fire_at: Option<String>,
    pub timezone: Option<String>,
    pub inputs_json: String,
    pub input_values_json: String,
    pub secrets_enc: Option<String>,
}

fn some_non_null(v: Option<&Value>) -> Option<Value> {
    v.filter(|v| !v.is_null()).cloned()
}

/// `newScheduleFrom` for a prompt or script schedule.
pub fn new_schedule(body: &Body, home: &Path) -> Result<NewSchedule, EditError> {
    let (prompt_kind, tick) = (Value::from("prompt"), Value::from("tick"));
    let kind = or(body, "kind", &prompt_kind).clone();
    let mode = or(body, "mode", &tick).clone();
    let always = mode == "always-on";
    let mut problems = name_problems(body, true);
    if !body.get("project_path").and_then(Value::as_str).is_some_and(|p| !p.is_empty()) {
        problems.push("project_path is required".into());
    }
    let cron_expr = match body.get("cron_expr").filter(|v| !v.is_null()) {
        Some(c) => Some(c.clone()),
        None if always => Some(Value::from("")),
        None => None,
    };
    let empty = Value::from("");
    let def = Definition {
        kind: Some(kind.clone()),
        mode: Some(mode.clone()),
        cron: if always && cron_expr.as_ref().is_some_and(|c| c == "") { None } else { cron_expr.clone() },
        prompt: Some(or(body, "prompt", &empty).clone()),
        script: some_non_null(body.get("script")),
        inputs: Some(or(body, "inputs", &Value::Array(vec![])).clone()),
        timeout_ms: body.get("timeout_ms").cloned(),
        max_turns: some_non_null(body.get("max_turns")),
        permission_mode: body.get("permission_mode").cloned(),
    };
    problems.extend(definition_problems(&def));
    let zone = body.get("timezone");
    if let Some(p) = zone_problem(zone) {
        problems.push(p);
    } else if zone.is_some_and(truthy) && kind != "script" {
        problems.push("Only a script or session schedule has a time zone".into());
    } else if zone.is_some_and(truthy) && mode == "tick" {
        if let Some(c) = cron_expr.as_ref().and_then(Value::as_str).filter(|c| !c.trim().is_empty()) {
            problems.extend(cron::problem(c, kind.as_str().unwrap_or(""), zone.and_then(Value::as_str)));
        }
    }
    if !problems.is_empty() {
        return Err(refuse(problems));
    }
    let kind_text = kind.as_str().unwrap().to_owned();
    let timezone = if mode == "tick" { canonical_zone(zone) } else { None };
    let (decls, inputs_json) = normalized(def.inputs.as_ref().unwrap());
    let (values, secret_values) = merge_inputs(&decls, &Map::new(), &Map::new(), body)?;
    let enabled = body.get("enabled") != Some(&Value::Bool(false));
    if enabled && kind_text == "script" {
        require_inputs(&decls, &values, &secret_values)?;
    }
    let cron_text = def.cron.as_ref().and_then(Value::as_str).unwrap_or("").to_owned();
    let next = if always {
        None
    } else {
        cron::next_fire_at(&cron_text, timezone.as_deref(), chrono::Utc::now()).map_err(|e| refuse(vec![e]))?
    };
    Ok(NewSchedule {
        name: body["name"].as_str().unwrap().trim().to_owned(),
        description: body.get("description").and_then(Value::as_str).unwrap_or("").to_owned(),
        cron_expr: cron_text,
        project_path: body["project_path"].as_str().unwrap().to_owned(),
        prompt: if kind_text == "prompt" { def.prompt.as_ref().and_then(Value::as_str).unwrap_or("").to_owned() } else { String::new() },
        script: if kind_text == "script" { def.script.as_ref().and_then(Value::as_str).map(str::to_owned) } else { None },
        permission_mode: def.permission_mode.as_ref().and_then(Value::as_str).map(str::to_owned),
        max_turns: def.max_turns.as_ref().and_then(integer).map(|n| n as i64),
        timeout_ms: def.timeout_ms.as_ref().and_then(integer).map_or_else(|| default_timeout_ms(&kind_text), |n| n as i64),
        enabled,
        next_fire_at: next,
        timezone,
        inputs_json,
        input_values_json: to_json(&values),
        secrets_enc: secrets::seal(home, &to_map(&secret_values)).map_err(|e| refuse(vec![e]))?,
        kind: kind_text,
        mode: mode.as_str().unwrap().to_owned(),
    })
}

const DEFINITION_FIELDS: [&str; 9] = ["kind", "mode", "cron_expr", "prompt", "script", "inputs", "timeout_ms", "max_turns", "permission_mode"];

fn column<'a>(current: &'a Value, key: &str) -> &'a Value {
    &current[key]
}

fn text(v: &str) -> Sql {
    Sql::Text(v.to_owned())
}

/// `scheduleChangesFrom` for a prompt or script schedule: the columns a PATCH changes.
pub fn changes(current: &Value, body: &Body, home: &Path) -> Result<Vec<(&'static str, Sql)>, EditError> {
    let mut problems = name_problems(body, false);
    if body.get("kind").is_some_and(|k| k != column(current, "kind")) {
        problems.push("A schedule's kind cannot change; create a new schedule instead".into());
    }
    if body.get("project_path").is_some_and(|p| !p.as_str().is_some_and(|p| !p.is_empty())) {
        problems.push("project_path is required".into());
    }
    let mode = or(body, "mode", column(current, "mode")).clone();
    let always = mode == "always-on";
    let cron_value = match body.get("cron_expr") {
        Some(c) => c.clone(),
        None if always => Value::from(""),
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
        kind: Some(column(current, "kind").clone()),
        mode: Some(mode.clone()),
        cron: if always && cron_value == "" { None } else { Some(cron_value.clone()) },
        prompt: Some(prompt.clone()),
        script: if script.is_null() { None } else { Some(script.clone()) },
        inputs: Some(inputs.clone()),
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
    let is_script = column(current, "kind") == "script";
    let mut out: Vec<(&'static str, Sql)> = Vec::new();
    for key in ["name", "description", "project_path"] {
        if let Some(v) = body.get(key) {
            let t = v.as_str().unwrap_or("");
            out.push((key, text(if key == "name" { t.trim() } else { t })));
        }
    }
    if defining {
        out.push(("mode", text(mode.as_str().unwrap_or("tick"))));
        out.push(("cron_expr", text(cron_value.as_str().unwrap_or(""))));
        out.push(("prompt", text(if is_script { "" } else { prompt.as_str().unwrap_or("") })));
        out.push(("script", if is_script { script.as_str().map_or(Sql::Null, text) } else { Sql::Null }));
        out.push(("permission_mode", text(permission.as_str().unwrap_or(""))));
        out.push(("max_turns", max_turns.as_ref().and_then(integer).map_or(Sql::Null, |n| Sql::Integer(n as i64))));
        out.push(("timeout_ms", Sql::Integer(timeout.as_ref().and_then(integer).map_or_else(|| column(current, "timeout_ms").as_i64().unwrap_or(1_800_000), |n| n as i64))));
    }
    let enabling = body.get("enabled").is_some_and(truthy) && column(current, "enabled").as_i64() == Some(0);
    let mut enabled_now = column(current, "enabled").as_i64() == Some(1);
    if let Some(e) = body.get("enabled") {
        out.push(("enabled", Sql::Integer(truthy(e) as i64)));
        enabled_now = truthy(e);
    }
    if always {
        out.push(("next_fire_at", Sql::Null));
    } else if body.contains_key("cron_expr") || body.contains_key("mode") || enabling {
        let next = cron::next_fire_at(cron_value.as_str().unwrap_or(""), column(current, "timezone").as_str(), chrono::Utc::now()).map_err(|e| refuse(vec![e]))?;
        out.push(("next_fire_at", next.map_or(Sql::Null, Sql::Text)));
    }
    if !is_script {
        return Ok(out);
    }
    let (decls, inputs_json) = normalized(&inputs);
    let saved_values: Map<String, Value> = serde_json::from_str(column(current, "input_values_json").as_str().unwrap_or("{}")).unwrap_or_default();
    // Unreadable with this PPM's key: whatever is sent replaces them; nothing sent keeps them as they are.
    let saved_secrets = secrets::read(home, column(current, "secrets_enc").as_str()).ok();
    let (values, secret_values) = merge_inputs(&decls, &saved_values, saved_secrets.as_ref().unwrap_or(&Map::new()), body)?;
    if column(current, "inputs_json").as_str() != Some(inputs_json.as_str()) {
        out.push(("inputs_json", Sql::Text(inputs_json)));
    }
    if !same_record(&values, &saved_values) {
        out.push(("input_values_json", Sql::Text(to_json(&values))));
    }
    let secrets_touched = body.contains_key("secrets") || body.contains_key("inputs");
    let secrets_changed = match &saved_secrets {
        None => body.contains_key("secrets"),
        Some(saved) => !same_record(&secret_values, saved),
    };
    let mut sealed_now = false;
    if secrets_touched && secrets_changed {
        out.push(("secrets_enc", secrets::seal(home, &to_map(&secret_values)).map_err(|e| refuse(vec![e]))?.map_or(Sql::Null, Sql::Text)));
        sealed_now = true;
    }
    let touches_inputs = body.contains_key("inputs") || body.contains_key("inputValues") || body.contains_key("secrets");
    if enabled_now && (enabling || touches_inputs) {
        let none: Ordered = vec![];
        let secrets_now = if saved_secrets.is_none() && !sealed_now { &none } else { &secret_values };
        require_inputs(&decls, &values, secrets_now)?;
    }
    Ok(out)
}
