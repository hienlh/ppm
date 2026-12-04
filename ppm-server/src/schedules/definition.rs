//! What makes a schedule definition valid, and a schedule as a shareable template
//! (`schedule-definition.ts`, `schedule-inputs.ts`, `schedule-template.ts`): one set of rules for the
//! routes and for import, so a template that imports is one the form would have accepted. Every value
//! is read as JavaScript reads it: `None` is `undefined`, a JSON `null` is still "defined", string
//! lengths count UTF-16 units.
use super::cron;
use serde_json::{json, Map, Value};

pub const NAME_MAX: usize = 100;
pub const DESCRIPTION_MAX: usize = 2000;
pub const PROMPT_MAX: usize = 100_000;
pub const SCRIPT_MAX_BYTES: usize = 1_000_000;
pub const INPUTS_MAX: usize = 50;
const INPUT_LABEL_MAX: usize = 100;
const INPUT_DESCRIPTION_MAX: usize = 500;
const MIN_TIMEOUT_MS: f64 = 10_000.0;
const MAX_TIMEOUT_MS: f64 = 6.0 * 60.0 * 60_000.0;
pub const MODES: [&str; 4] = ["default", "acceptEdits", "plan", "bypassPermissions"];

/// A session schedule's turn runs on its chat's own settings; its value only fills the column.
pub fn default_timeout_ms(kind: &str) -> i64 {
    if kind == "script" { 300_000 } else { 1_800_000 }
}

pub fn len16(s: &str) -> usize {
    s.encode_utf16().count()
}
/// `Number.isInteger`.
pub fn integer(v: &Value) -> Option<f64> {
    v.as_f64().filter(|f| f.is_finite() && f.fract() == 0.0)
}

/// The fields `definitionProblems` reads, in the template's spelling. `None` is `undefined`.
#[derive(Default, Clone)]
pub struct Definition {
    pub kind: Option<Value>,
    pub mode: Option<Value>,
    pub cron: Option<Value>,
    pub prompt: Option<Value>,
    pub script: Option<Value>,
    pub inputs: Option<Value>,
    pub timeout_ms: Option<Value>,
    pub max_turns: Option<Value>,
    pub permission_mode: Option<Value>,
}

fn is(v: &Option<Value>, text: &str) -> bool {
    v.as_ref().is_some_and(|v| v == text)
}

pub fn definition_problems(d: &Definition) -> Vec<String> {
    let kind = match d.kind.as_ref().and_then(Value::as_str) {
        Some(k @ ("prompt" | "script")) => k,
        _ => return vec!["kind must be \"prompt\" or \"script\"".into()],
    };
    let mut errors = Vec::new();
    let tick = is(&d.mode, "tick");
    let always = is(&d.mode, "always-on");
    if !tick && !always {
        errors.push("mode must be \"tick\" or \"always-on\"".into());
    } else if kind == "prompt" && !tick {
        errors.push("A prompt schedule runs on a cron; it cannot be always on".into());
    }
    if tick {
        match d.cron.as_ref().and_then(Value::as_str).filter(|c| !c.trim().is_empty()) {
            None => errors.push("A tick schedule needs a cron expression".into()),
            Some(c) => errors.extend(cron::problem(c, kind, None)),
        }
    } else if always && d.cron.as_ref().is_some_and(|c| c != "") {
        errors.push("An always-on schedule has no cron expression".into());
    }
    if kind == "prompt" {
        match d.prompt.as_ref().and_then(Value::as_str).filter(|p| !p.trim().is_empty()) {
            None => errors.push("A prompt schedule needs a prompt".into()),
            Some(p) if len16(p) > PROMPT_MAX => errors.push(format!("The prompt is longer than {PROMPT_MAX} characters")),
            _ => {}
        }
        if d.script.as_ref().is_some_and(|s| !s.is_null() && s != "") {
            errors.push("A prompt schedule has no script".into());
        }
        let has_inputs = match &d.inputs {
            Some(Value::Array(a)) => !a.is_empty(),
            Some(_) => true,
            None => false,
        };
        if has_inputs {
            errors.push("Only a script schedule has inputs".into());
        }
    } else {
        match d.script.as_ref().and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
            None => errors.push("A script schedule needs a script".into()),
            Some(s) if s.len() > SCRIPT_MAX_BYTES => errors.push("The script is larger than 1 MB".into()),
            _ => {}
        }
        if d.prompt.as_ref().is_some_and(|p| p != "") {
            errors.push("A script schedule has no prompt".into());
        }
        if let Some(inputs) = &d.inputs {
            errors.extend(input_decl_problems(inputs));
        }
    }
    if let Some(t) = &d.timeout_ms {
        if always {
            errors.push("An always-on schedule has no run timeout".into());
        } else if !integer(t).is_some_and(|n| (MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS).contains(&n)) {
            errors.push("timeoutMs must be a whole number of milliseconds between 10 seconds and 6 hours".into());
        }
    }
    if let (Some(_), "script") = (&d.max_turns, kind) {
        errors.push("Only a prompt schedule has maxTurns".into());
    } else if d.max_turns.as_ref().is_some_and(|m| !integer(m).is_some_and(|n| n >= 1.0)) {
        errors.push("maxTurns must be a whole number of at least 1".into());
    }
    if let Some(p) = &d.permission_mode {
        if !p.as_str().is_some_and(|p| MODES.contains(&p)) {
            errors.push(format!("permissionMode must be one of {}", MODES.join(", ")));
        }
    }
    errors
}

fn input_key_ok(key: &str) -> bool {
    let b = key.as_bytes();
    !b.is_empty() && b.len() <= 64 && (b[0].is_ascii_alphabetic() || b[0] == b'_') && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}
const INPUT_TYPES: [&str; 4] = ["text", "number", "boolean", "secret"];
const INPUT_FIELDS: [&str; 6] = ["key", "label", "type", "required", "default", "description"];

/// Whether `value` has the type `decl_type` says (a secret is a string).
pub fn value_fits(decl_type: &str, value: &Value) -> bool {
    match decl_type {
        "number" => value.as_f64().is_some_and(f64::is_finite),
        "boolean" => value.is_boolean(),
        _ => value.is_string(),
    }
}

/// Every problem with a list of input declarations, one sentence each.
pub fn input_decl_problems(inputs: &Value) -> Vec<String> {
    let Some(list) = inputs.as_array() else { return vec!["inputs must be a list".into()] };
    let mut errors = Vec::new();
    if list.len() > INPUTS_MAX {
        errors.push(format!("At most {INPUTS_MAX} inputs"));
    }
    let mut seen = std::collections::HashSet::new();
    for (i, input) in list.iter().enumerate() {
        let at = format!("inputs[{i}]");
        let Some(obj) = input.as_object() else {
            errors.push(format!("{at} must be an object"));
            continue;
        };
        for field in obj.keys() {
            if !INPUT_FIELDS.contains(&field.as_str()) {
                errors.push(format!("{at}: unknown field \"{field}\""));
            }
        }
        let key = obj.get("key").and_then(Value::as_str).filter(|k| input_key_ok(k));
        match (obj.get("key"), key) {
            (_, Some(k)) if !seen.insert(k.to_owned()) => errors.push(format!("{at}: key \"{k}\" is declared twice")),
            (_, Some(_)) => {}
            _ => errors.push(format!("{at}: key must be a letter or _ followed by letters, digits or _ (64 at most)")),
        }
        let name = match obj.get("key").and_then(Value::as_str) {
            Some(k) => format!("input \"{k}\""),
            None => at.clone(),
        };
        if !obj.get("label").and_then(Value::as_str).is_some_and(|l| !l.trim().is_empty() && len16(l) <= INPUT_LABEL_MAX) {
            errors.push(format!("{name}: label must be 1-{INPUT_LABEL_MAX} characters"));
        }
        let ty = obj.get("type").and_then(Value::as_str).filter(|t| INPUT_TYPES.contains(t));
        if ty.is_none() {
            errors.push(format!("{name}: type must be text, number, boolean or secret"));
        }
        if obj.get("required").is_some_and(|r| !r.is_boolean()) {
            errors.push(format!("{name}: required must be true or false"));
        }
        if obj.get("description").is_some_and(|d| !d.as_str().is_some_and(|d| len16(d) <= INPUT_DESCRIPTION_MAX)) {
            errors.push(format!("{name}: description must be text of at most {INPUT_DESCRIPTION_MAX} characters"));
        }
        if let Some(default) = obj.get("default") {
            match ty {
                Some("secret") => errors.push(format!("{name}: a secret cannot have a default, or the file would be sharing it")),
                Some(t) if !value_fits(t, default) => {
                    errors.push(format!("{name}: default must be a {}", if t == "text" { "string" } else { t }));
                }
                _ => {}
            }
        }
    }
    errors
}

/// A value to set, or `null` to clear it (back to the default; a cleared secret is unset).
pub type Patch = Map<String, Value>;

fn type_name(decl_type: &str) -> &str {
    if decl_type == "text" || decl_type == "secret" { "text" } else { decl_type }
}

fn decl_of<'a>(decls: &'a [Value], key: &str) -> Option<&'a Value> {
    decls.iter().find(|d| d["key"] == key)
}

/// Problems with values a caller supplies: `values` for ordinary inputs, `secrets` for secret ones.
pub fn input_value_problems(decls: &[Value], values: &Patch, secrets: &Patch) -> Vec<String> {
    let mut errors = Vec::new();
    for (key, value) in values {
        match decl_of(decls, key) {
            None => errors.push(format!("No input named \"{key}\"")),
            Some(d) if d["type"] == "secret" => errors.push(format!("\"{key}\" is a secret; set it as a secret")),
            Some(d) if !value.is_null() && !value_fits(d["type"].as_str().unwrap_or(""), value) => {
                errors.push(format!("\"{key}\" must be {}", type_name(d["type"].as_str().unwrap_or(""))));
            }
            _ => {}
        }
    }
    for (key, value) in secrets {
        match decl_of(decls, key) {
            None => errors.push(format!("No input named \"{key}\"")),
            Some(d) if d["type"] != "secret" => errors.push(format!("\"{key}\" is not a secret")),
            Some(_) if !value.is_null() && !value.as_str().is_some_and(|s| !s.is_empty()) => {
                errors.push(format!("The secret \"{key}\" must be non-empty text"));
            }
            _ => {}
        }
    }
    errors
}

/// Required inputs with nothing to run on: no value, no default, and for a secret, nothing saved.
pub fn missing_required(decls: &[Value], values: &Map<String, Value>, secrets_set: &[String]) -> Vec<String> {
    decls
        .iter()
        .filter(|d| d["required"] == true)
        .filter(|d| {
            let key = d["key"].as_str().unwrap_or("");
            if d["type"] == "secret" { !secrets_set.iter().any(|s| s == key) } else { !values.contains_key(key) && d.get("default").is_none() }
        })
        .map(|d| d["key"].as_str().unwrap_or("").to_owned())
        .collect()
}

/// Declarations in one spelling: fields in a fixed order, `required` only when true.
pub fn normalize_inputs(decls: &[Value]) -> Vec<Vec<(&'static str, Value)>> {
    decls
        .iter()
        .map(|d| {
            let mut out = vec![("key", d["key"].clone()), ("label", d["label"].clone()), ("type", d["type"].clone())];
            if d["required"] == true {
                out.push(("required", json!(true)));
            }
            if let Some(default) = d.get("default") {
                out.push(("default", default.clone()));
            }
            if d["description"].as_str().is_some_and(|s| !s.is_empty()) {
                out.push(("description", d["description"].clone()));
            }
            out
        })
        .collect()
}

/// JSON text of `pairs` as an object in that order (JavaScript's own key order).
pub fn ordered_json(pairs: &[(&str, Value)]) -> String {
    let body: Vec<String> = pairs.iter().map(|(k, v)| format!("{}:{}", Value::from(*k), js_json(v))).collect();
    format!("{{{}}}", body.join(","))
}

/// A number as JavaScript prints it: every number is a double, a whole one has no fraction, and
/// the exponent form starts at 1e21 and below 1e-6.
pub fn js_number_text(f: f64) -> String {
    if !f.is_finite() {
        return "null".into();
    }
    if f == 0.0 {
        return "0".into();
    }
    if f.abs() >= 1e21 || f.abs() < 1e-6 {
        let text = format!("{f:e}");
        return match text.split_once('e') {
            Some((m, e)) if !e.starts_with('-') => format!("{m}e+{e}"),
            _ => text,
        };
    }
    format!("{f}")
}

/// `JSON.stringify` of a value: a whole float prints as an integer.
pub fn js_json(v: &Value) -> String {
    match v {
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() || n.as_i64().is_some_and(|i| i.unsigned_abs() > (1 << 53)) || n.as_u64().is_some_and(|u| u > (1 << 53)) => js_number_text(f),
            _ => n.to_string(),
        },
        Value::Array(a) => format!("[{}]", a.iter().map(js_json).collect::<Vec<_>>().join(",")),
        Value::Object(o) => format!("{{{}}}", o.iter().map(|(k, v)| format!("{}:{}", Value::from(k.as_str()), js_json(v))).collect::<Vec<_>>().join(",")),
        other => other.to_string(),
    }
}

/// `resolveInputValues`: what a script sees as `ctx.inputs`: the value, else the default, else nothing.
pub fn resolve_inputs(decls: &[Value], values: &Map<String, Value>, secrets: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    for d in decls {
        let key = d["key"].as_str().unwrap_or("");
        let value = if d["type"] == "secret" { secrets.get(key).cloned() } else { values.get(key).cloned().or_else(|| d.get("default").cloned()) };
        if let Some(v) = value {
            out.insert(key.to_owned(), v);
        }
    }
    Value::Object(out)
}

// ---- templates ----

pub const TEMPLATE_VERSION: i64 = 1;
pub const TEMPLATE_SUFFIX: &str = ".ppm-schedule.json";
const FIELDS: [&str; 12] = ["ppmScheduleTemplate", "name", "description", "kind", "mode", "cron", "prompt", "script", "inputs", "timeoutMs", "maxTurns", "permissionMode"];
const INPUT_ORDER: [&str; 6] = ["key", "label", "type", "required", "default", "description"];

/// The known fields of `data` in the written order, inputs included; absent fields stay absent.
/// Serialised in that order by `ordered_json`; as a `Value` the order is the map's.
pub(crate) fn ordered(data: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    for field in FIELDS {
        let Some(v) = data.get(field) else { continue };
        let v = match (field, v) {
            ("inputs", Value::Array(list)) => Value::Array(
                list.iter()
                    .map(|i| {
                        let mut o = Map::new();
                        for k in INPUT_ORDER {
                            if let Some(x) = i.get(k) {
                                o.insert(k.to_owned(), x.clone());
                            }
                        }
                        Value::Object(o)
                    })
                    .collect(),
            ),
            _ => v.clone(),
        };
        out.insert(field.to_owned(), v);
    }
    Value::Object(out)
}

/// `parseScheduleTemplate`: the template as a value, or every problem with the file.
pub fn parse_template(input: &Value) -> Result<Value, Vec<String>> {
    let parsed;
    let data = match input {
        Value::String(text) => match serde_json::from_str::<Value>(text) {
            Ok(v) => {
                parsed = v;
                &parsed
            }
            Err(_) => return Err(vec!["This file is not JSON".into()]),
        },
        other => other,
    };
    let Some(obj) = data.as_object().filter(|o| o.contains_key("ppmScheduleTemplate")) else {
        return Err(vec!["This is not a PPM schedule template (it has no ppmScheduleTemplate field)".into()]);
    };
    let version = &obj["ppmScheduleTemplate"];
    if version != &json!(TEMPLATE_VERSION) {
        return Err(vec![match version.as_f64() {
            Some(n) if n > TEMPLATE_VERSION as f64 => format!("This template was made by a newer PPM (format {}); update PPM to import it", js_json(version)),
            _ => format!("Unknown template format: {}", js_json(version)),
        }]);
    }
    let mut errors = Vec::new();
    for field in obj.keys() {
        if !FIELDS.contains(&field.as_str()) {
            errors.push(format!("Unknown field \"{field}\""));
        }
    }
    if !obj.get("name").and_then(Value::as_str).is_some_and(|n| !n.trim().is_empty() && len16(n) <= NAME_MAX) {
        errors.push(format!("name must be 1-{NAME_MAX} characters"));
    }
    if obj.get("description").is_some_and(|d| !d.as_str().is_some_and(|d| len16(d) <= DESCRIPTION_MAX)) {
        errors.push(format!("description must be text of at most {DESCRIPTION_MAX} characters"));
    }
    errors.extend(definition_problems(&Definition {
        kind: obj.get("kind").cloned(),
        mode: obj.get("mode").cloned(),
        cron: obj.get("cron").cloned(),
        prompt: obj.get("prompt").cloned(),
        script: obj.get("script").cloned(),
        inputs: obj.get("inputs").cloned(),
        timeout_ms: obj.get("timeoutMs").cloned(),
        max_turns: obj.get("maxTurns").cloned(),
        permission_mode: obj.get("permissionMode").cloned(),
    }));
    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(ordered(obj))
}

/// A path that only means something on the machine it was written on.
fn absolute_path(s: &str) -> bool {
    let b = s.as_bytes();
    s.starts_with('/')
        || s == "~"
        || s.starts_with("~/")
        || s.starts_with("~\\")
        || s.starts_with("\\\\")
        || (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'))
}

/// The schedule fields an export reads, as the server holds them.
pub struct Source<'a> {
    pub name: &'a str,
    pub description: &'a str,
    pub kind: &'a str,
    pub mode: &'a str,
    pub cron_expr: &'a str,
    pub prompt: &'a str,
    pub script: Option<&'a str>,
    pub inputs: &'a [Value],
    pub input_values: &'a Map<String, Value>,
    pub timeout_ms: i64,
    pub max_turns: Option<i64>,
    pub permission_mode: &'a str,
}

/// `templateFromSchedule`: a template of the schedule, and a warning for each line that names a
/// path of this machine. A non-secret input's current value becomes its default unless it is an absolute path.
pub fn template_from(s: &Source, machine_paths: &[String]) -> (Value, Vec<String>) {
    let mut warnings = Vec::new();
    let inputs: Vec<Value> = s
        .inputs
        .iter()
        .map(|decl| {
            let mut rest = decl.as_object().cloned().unwrap_or_default();
            let declared = rest.remove("default");
            if decl["type"] == "secret" {
                return Value::Object(rest);
            }
            let key = decl["key"].as_str().unwrap_or("");
            let current = s.input_values.get(key);
            let is_path = current.and_then(Value::as_str).is_some_and(absolute_path);
            if is_path {
                warnings.push(format!("The value of \"{key}\" is a path on this machine, so it was left out"));
            }
            let value = if current.is_none() || is_path { declared } else { current.cloned() };
            if let Some(v) = value {
                rest.insert("default".into(), v);
            }
            Value::Object(rest)
        })
        .collect();
    let mut raw = Map::new();
    raw.insert("ppmScheduleTemplate".into(), json!(TEMPLATE_VERSION));
    raw.insert("name".into(), json!(s.name));
    if !s.description.is_empty() {
        raw.insert("description".into(), json!(s.description));
    }
    raw.insert("kind".into(), json!(s.kind));
    raw.insert("mode".into(), json!(s.mode));
    if s.mode == "tick" {
        raw.insert("cron".into(), json!(s.cron_expr));
    }
    if s.kind == "prompt" {
        raw.insert("prompt".into(), json!(s.prompt));
    } else {
        raw.insert("script".into(), json!(s.script.unwrap_or("")));
        raw.insert("inputs".into(), Value::Array(inputs));
    }
    if s.mode == "tick" {
        raw.insert("timeoutMs".into(), json!(s.timeout_ms));
    }
    if let Some(m) = s.max_turns {
        raw.insert("maxTurns".into(), json!(m));
    }
    raw.insert("permissionMode".into(), json!(s.permission_mode));
    let body = if s.kind == "prompt" { s.prompt } else { s.script.unwrap_or("") };
    let paths: Vec<&String> = machine_paths.iter().filter(|p| p.chars().count() > 1).collect();
    for (i, line) in body.split('\n').enumerate() {
        if let Some(hit) = paths.iter().find(|p| line.contains(p.as_str())) {
            if warnings.len() < 20 {
                warnings.push(format!("Line {} mentions {hit}, which only exists on this machine", i + 1));
            }
        }
    }
    (ordered(&raw), warnings)
}

/// `scheduleTemplateFileName`.
pub fn template_file_name(name: &str) -> String {
    let folded = icu_normalizer::DecomposingNormalizer::new_nfkd().normalize(&name.replace('đ', "d").replace('Đ', "D")).to_lowercase();
    let mut slug = String::new();
    for c in folded.chars().filter(|c| !('\u{300}'..='\u{36f}').contains(c)) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            slug.push(c);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug: String = slug.trim_matches('-').chars().take(60).collect();
    format!("{}{TEMPLATE_SUFFIX}", if slug.is_empty() { "schedule" } else { &slug })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_fold_accents() {
        assert_eq!(template_file_name("Báo cáo Đêm!"), "bao-cao-dem.ppm-schedule.json");
        assert_eq!(template_file_name("!!!"), "schedule.ppm-schedule.json");
        assert_eq!(template_file_name(&"a".repeat(70)), format!("{}{TEMPLATE_SUFFIX}", "a".repeat(60)));
    }

    #[test]
    fn whole_floats_print_as_integers() {
        assert_eq!(js_json(&serde_json::from_str::<Value>("{\"a\":5.0,\"b\":1.5}").unwrap()), "{\"a\":5,\"b\":1.5}");
        assert_eq!(js_number_text(12345678901234567890.0), "12345678901234567000");
        assert_eq!(js_number_text(1e21), "1e+21");
        assert_eq!(js_number_text(1.5e-7), "1.5e-7");
    }

    #[test]
    fn declarations_are_listed_with_every_problem() {
        let p = input_decl_problems(&json!([{"key":"1x","label":"","type":"nope","extra":1},{"key":"a","label":"A","type":"secret","default":"x"},{"key":"a","label":"A","type":"text"}]));
        assert_eq!(p.len(), 6, "{p:?}");
        assert!(p.iter().any(|m| m.contains("declared twice")));
    }
}
