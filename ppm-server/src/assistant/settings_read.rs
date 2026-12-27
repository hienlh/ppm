//! Settings → PPM Assistant, read and checked the way the reference's `readAssistantSettings` does:
//! every problem found is listed in order (a save answers them joined with "; "), and the value holds what was
//! valid. Lengths are JavaScript's (UTF-16 units) and `trim` is JavaScript's, so a limit trips at the same text.
use regex::Regex;
use serde_json::{json, Map, Value};
use std::sync::LazyLock;

pub const INSTRUCTIONS_MAX_CHARS: usize = 8000;
pub const MAX_SERVERS: usize = 20;
pub const TEMPLATE_MAX_BYTES: usize = 16384;
const MAX_NAME: usize = 48;
const MAX_COMMAND: usize = 1024;
const MAX_ARGS: usize = 64;
const MAX_ARG: usize = 4096;
const MAX_PAIRS: usize = 32;
const MAX_VALUE: usize = 8192;
const MAX_MODEL: usize = 200;
const REPORT_FILE_DIRS_MAX: usize = 20;
const REPORT_FILE_DIR_MAX_CHARS: usize = 1024;
const DB_WRITE_CONNECTIONS_MAX: usize = 50;
const PERSONA_NAME_MAX: usize = 32;
const PERSONA_SOUL_MAX: usize = 2000;
const PERSONA_FORMS_MAX: usize = 12;
const PERSONA_FIELD_MAX: usize = 40;
const PERSONA_WHEN_MAX: usize = 200;
pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
pub const MANAGER_MODES: [&str; 4] = ["plan", "default", "acceptEdits", "bypassPermissions"];

static NAME_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_-]*$").unwrap());
static ENV_KEY_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").unwrap());
static HEADER_KEY_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[!#$%&'*+.^_`|~0-9A-Za-z-]+$").unwrap());
static PROVIDER_ID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9_-]{1,40}$").unwrap());
static ID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{1,64}$").unwrap());
static HHMM_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([01]\d|2[0-3]):([0-5]\d)$").unwrap());
static ABSOLUTE_DIR_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:[A-Za-z]:[\\/]|/|~(?:[\\/]|$))").unwrap());
static UNC_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\\/]{2}").unwrap());

/// JavaScript's `String.prototype.trim` whitespace: Rust's differs on U+0085 and U+FEFF.
fn js_space(c: char) -> bool {
    c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}')
}
pub fn js_trim(s: &str) -> &str {
    s.trim_matches(js_space)
}
/// JavaScript's `.length`.
pub fn len16(s: &str) -> usize {
    s.encode_utf16().count()
}
/// `s.slice(0, max)`, cut on a whole character.
fn cut16(s: &str, max: usize) -> String {
    let mut n = 0;
    s.chars().take_while(|c| {
        n += c.len_utf16();
        n <= max
    }).collect()
}

/// Case and `-`/`_` folded, the way two names are compared for clashes.
pub fn fold_name(name: &str) -> String {
    name.to_lowercase().replace('_', "-")
}

/// Why a server name cannot be used, or None.
pub fn name_error(name: &str) -> Option<String> {
    if name.is_empty() {
        return Some("Name is required".into());
    }
    if len16(name) > MAX_NAME {
        return Some(format!("Name must be at most {MAX_NAME} characters"));
    }
    if !NAME_RE.is_match(name) {
        return Some("Name must start with a letter or digit and use only letters, digits, - and _".into());
    }
    if name.contains("__") {
        return Some("Name cannot contain two underscores in a row".into());
    }
    let folded = fold_name(name);
    let bare = folded.trim_end_matches(['-', '_']);
    if ["ppm-assistant", "ppm_assistant"].iter().any(|r| fold_name(r) == bare) {
        return Some(format!("\"{name}\" is the Assistant's own tool server"));
    }
    if ["ppm-sessions", "ppm_sessions"].iter().any(|r| fold_name(r) == bare) {
        return Some(format!("\"{name}\" is PPM's session tool server"));
    }
    None
}

fn record(v: &Value) -> Option<&Map<String, Value>> {
    v.as_object()
}
/// A JSON number that JavaScript would call a safe integer.
fn safe_int(v: &Value) -> Option<i64> {
    let f = v.as_f64()?;
    (f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_991.0).then_some(f as i64)
}

fn read_pairs(raw: Option<&Value>, key_re: &Regex, what: &str, at: &str, errors: &mut Vec<String>) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(raw) = raw.filter(|v| !v.is_null()) else { return out };
    let Some(entries) = record(raw) else {
        errors.push(format!("{at}: {what} must be an object"));
        return out;
    };
    if entries.len() > MAX_PAIRS {
        errors.push(format!("{at}: at most {MAX_PAIRS} {what}"));
    }
    for (key, value) in entries.iter().take(MAX_PAIRS) {
        if !key_re.is_match(key) {
            errors.push(format!("{at}: \"{key}\" is not a valid {}", if what == "headers" { "header name" } else { "variable name" }));
            continue;
        }
        let Some(text) = value.as_str() else {
            errors.push(format!("{at}: {key} must be text"));
            continue;
        };
        if len16(text) > MAX_VALUE {
            errors.push(format!("{at}: {key} is too long"));
            continue;
        }
        if what == "headers" && text.contains(['\r', '\n']) {
            errors.push(format!("{at}: {key} cannot contain a line break"));
            continue;
        }
        out.insert(key.clone(), json!(text));
    }
    out
}

fn read_server(raw: &Value, index: usize, errors: &mut Vec<String>) -> Option<Value> {
    let place = format!("MCP server {}", index + 1);
    let Some(raw) = record(raw) else {
        errors.push(format!("{place} is not an object"));
        return None;
    };
    let name = raw.get("name").and_then(Value::as_str).map(js_trim).unwrap_or("");
    if let Some(e) = name_error(name) {
        errors.push(format!("{place}: {e}"));
        return None;
    }
    let at = format!("MCP server \"{name}\"");
    let id = raw.get("id").and_then(Value::as_str).filter(|s| ID_RE.is_match(s)).unwrap_or("");
    let enabled = raw.get("enabled") != Some(&json!(false));
    match raw.get("transport").and_then(Value::as_str) {
        Some("stdio") => {
            let command = raw.get("command").and_then(Value::as_str).map(js_trim).unwrap_or("");
            if command.is_empty() {
                errors.push(format!("{at}: command is required"));
                return None;
            }
            if len16(command) > MAX_COMMAND {
                errors.push(format!("{at}: command is too long"));
                return None;
            }
            let args = match raw.get("args") {
                None | Some(Value::Null) => Some(vec![]),
                Some(Value::Array(a)) if a.len() <= MAX_ARGS => a.iter().map(|v| v.as_str().filter(|s| len16(s) <= MAX_ARG).map(str::to_owned)).collect::<Option<Vec<_>>>(),
                _ => None,
            };
            let Some(args) = args else {
                errors.push(format!("{at}: arguments must be at most {MAX_ARGS} pieces of text"));
                return None;
            };
            let env = read_pairs(raw.get("env"), &ENV_KEY_RE, "variables", &at, errors);
            Some(json!({"id":id,"name":name,"enabled":enabled,"transport":"stdio","command":command,"args":args,"env":env}))
        }
        Some("http") => {
            let url = raw.get("url").and_then(Value::as_str).map(js_trim).unwrap_or("");
            if !url::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https")) {
                errors.push(format!("{at}: URL must be an http:// or https:// address"));
                return None;
            }
            let headers = read_pairs(raw.get("headers"), &HEADER_KEY_RE, "headers", &at, errors);
            Some(json!({"id":id,"name":name,"enabled":enabled,"transport":"http","url":url,"headers":headers}))
        }
        _ => {
            errors.push(format!("{at}: transport must be stdio or http"));
            None
        }
    }
}

fn read_providers(raw: Option<&Value>, errors: &mut Vec<String>) -> Value {
    let mut out = Map::new();
    let Some(raw) = raw.filter(|v| !v.is_null()) else { return json!({}) };
    let Some(entries) = record(raw) else {
        errors.push("providers must be an object".into());
        return json!({});
    };
    for (id, value) in entries {
        if !PROVIDER_ID_RE.is_match(id) {
            errors.push(format!("\"{id}\" is not a provider id"));
            continue;
        }
        let Some(value) = record(value) else {
            errors.push(format!("providers.{id} must be an object"));
            continue;
        };
        let mut entry = Map::new();
        match value.get("model") {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) if s.is_empty() => {}
            Some(Value::String(s)) if len16(js_trim(s)) <= MAX_MODEL => {
                if !js_trim(s).is_empty() {
                    entry.insert("model".into(), json!(js_trim(s)));
                }
            }
            Some(_) => errors.push(format!("providers.{id}.model is not a model name")),
        }
        match value.get("effort") {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) if s.is_empty() => {}
            Some(Value::String(s)) if EFFORTS.contains(&s.as_str()) => {
                entry.insert("effort".into(), json!(s));
            }
            Some(_) => errors.push(format!("providers.{id}.effort must be one of {}", EFFORTS.join(", "))),
        }
        if !entry.is_empty() {
            out.insert(id.clone(), Value::Object(entry));
        }
    }
    Value::Object(out)
}

fn is_control(c: char) -> bool {
    matches!(c, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}' | '\u{2028}' | '\u{2029}')
}
fn is_bidi(c: char) -> bool {
    matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}
/// Bidi controls dropped, controls and runs of whitespace turned into one space, trimmed.
fn one_line(raw: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for c in raw.chars().filter(|c| !is_bidi(*c)) {
        if is_control(c) || js_space(c) {
            gap = true;
        } else {
            if gap {
                out.push(' ');
                gap = false;
            }
            out.push(c);
        }
    }
    if gap {
        out.push(' ');
    }
    js_trim(&out).to_owned()
}
fn read_line(raw: Option<&Value>, max: usize, what: &str, errors: &mut Vec<String>) -> String {
    let Some(raw) = raw.filter(|v| !v.is_null()) else { return String::new() };
    let Some(s) = raw.as_str() else {
        errors.push(format!("{what} must be text"));
        return String::new();
    };
    let text = one_line(s);
    if len16(&text) > max {
        errors.push(format!("{what} must be at most {max} characters"));
        return js_trim(&cut16(&text, max)).to_owned();
    }
    text
}

fn read_persona(raw: Option<&Value>, errors: &mut Vec<String>) -> Value {
    let empty = json!({"name":"","address_forms":[],"soul":""});
    let Some(raw) = raw.filter(|v| !v.is_null()) else { return empty };
    let Some(raw) = record(raw) else {
        errors.push("persona must be an object".into());
        return empty;
    };
    let name = read_line(raw.get("name"), PERSONA_NAME_MAX, "The Assistant's name", errors);
    let mut forms: Vec<Value> = vec![];
    match raw.get("address_forms") {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            for (i, item) in items.iter().enumerate() {
                let place = format!("Form of address {}", i + 1);
                let Some(item) = record(item) else {
                    errors.push(format!("{place} is not an object"));
                    continue;
                };
                let user = read_line(item.get("user"), PERSONA_FIELD_MAX, &format!("{place}: what it calls you"), errors);
                let own = read_line(item.get("self"), PERSONA_FIELD_MAX, &format!("{place}: what it calls itself"), errors);
                let when = read_line(item.get("when"), PERSONA_WHEN_MAX, &format!("{place}: when to use it"), errors);
                if user.is_empty() {
                    if !own.is_empty() || !when.is_empty() {
                        errors.push(format!("{place}: say what it calls you"));
                    }
                    continue;
                }
                forms.push(json!({"user":user,"self":own,"when":when}));
            }
            if forms.len() > PERSONA_FORMS_MAX {
                errors.push(format!("at most {PERSONA_FORMS_MAX} forms of address"));
                forms.truncate(PERSONA_FORMS_MAX);
            }
        }
        Some(_) => errors.push("address_forms must be a list".into()),
    }
    let mut soul = String::new();
    if let Some(v) = raw.get("soul").filter(|v| !v.is_null()) {
        match v.as_str() {
            None => errors.push("The Assistant's personality must be text".into()),
            Some(s) => {
                soul = js_trim(s).to_owned();
                if len16(&soul) > PERSONA_SOUL_MAX {
                    errors.push(format!("The Assistant's personality must be at most {PERSONA_SOUL_MAX} characters"));
                    soul = js_trim(&cut16(&soul, PERSONA_SOUL_MAX)).to_owned();
                }
            }
        }
    }
    json!({"name":name,"address_forms":forms,"soul":soul})
}

fn clock(v: &Value) -> bool {
    v.as_str().is_some_and(|s| HHMM_RE.is_match(s))
}

fn read_quiet_hours(raw: Option<&Value>, errors: &mut Vec<String>) -> Value {
    let mut out = json!({"enabled":false,"start":"22:00","end":"07:00"});
    let Some(raw) = raw.filter(|v| !v.is_null()) else { return out };
    let Some(raw) = record(raw) else {
        errors.push("quiet_hours must be an object".into());
        return out;
    };
    if let Some(v) = raw.get("enabled") {
        if v.is_boolean() {
            out["enabled"] = v.clone();
        } else {
            errors.push("quiet_hours.enabled must be true or false".into());
        }
    }
    for key in ["start", "end"] {
        let Some(v) = raw.get(key) else { continue };
        if clock(v) {
            out[key] = v.clone();
        } else {
            errors.push(format!("quiet_hours.{key} must be a time as HH:MM"));
        }
    }
    out
}

fn read_digest(raw: Option<&Value>, errors: &mut Vec<String>) -> Value {
    let mut out = json!({"enabled":true,"time":"08:00"});
    let Some(raw) = raw.filter(|v| !v.is_null()) else { return out };
    let Some(raw) = record(raw) else {
        errors.push("digest must be an object".into());
        return out;
    };
    if let Some(v) = raw.get("enabled") {
        if v.is_boolean() {
            out["enabled"] = v.clone();
        } else {
            errors.push("digest.enabled must be true or false".into());
        }
    }
    if let Some(v) = raw.get("time") {
        if clock(v) {
            out["time"] = v.clone();
        } else {
            errors.push("digest.time must be a time as HH:MM".into());
        }
    }
    out
}

fn read_time_zone(raw: Option<&Value>, name: &str, errors: &mut Vec<String>) -> Option<String> {
    match raw {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(Value::String(s)) if len16(s) <= 64 && jiff::tz::TimeZone::get(s).is_ok() => Some(s.clone()),
        Some(_) => {
            errors.push(format!("{name} must be an IANA time zone name"));
            None
        }
    }
}

pub(crate) const WATCHED_MACHINES_MAX: usize = 8;

/// The machines whose Tailscale state the Assistant's live state shows (ppm/404 P2): host names or MagicDNS names,
/// at most 8 of 1-64 characters, no repeats. `null`, a missing key or an empty list means none.
fn read_watched_machines(raw: Option<&Value>, errors: &mut Vec<String>) -> Option<Vec<String>> {
    let raw = raw.filter(|v| !v.is_null())?;
    let problem = "watched_machines must be a list of up to 8 Tailscale machine names (1-64 characters each)";
    let Some(items) = raw.as_array() else {
        errors.push(problem.into());
        return None;
    };
    let mut out: Vec<String> = Vec::new();
    for item in items {
        match item.as_str().map(str::trim) {
            Some(s) if !s.is_empty() && len16(s) <= 64 && !s.chars().any(char::is_control) => {
                // Case-insensitive for every letter, as the Settings field does (`toLowerCase`).
                if !out.iter().any(|o| o.to_lowercase() == s.to_lowercase()) {
                    out.push(s.to_owned());
                }
            }
            _ => {
                errors.push(problem.into());
                return None;
            }
        }
    }
    if out.len() > WATCHED_MACHINES_MAX {
        errors.push(problem.into());
        return None;
    }
    (!out.is_empty()).then_some(out)
}

fn read_report_dirs(raw: Option<&Value>, errors: &mut Vec<String>) -> Vec<String> {
    let Some(raw) = raw.filter(|v| !v.is_null()) else { return vec![] };
    let Some(items) = raw.as_array() else {
        errors.push("report_file_dirs must be a list".into());
        return vec![];
    };
    let mut out: Vec<String> = vec![];
    for item in items {
        let Some(s) = item.as_str() else {
            errors.push("report_file_dirs must hold folder paths".into());
            continue;
        };
        let dir = js_trim(s);
        if dir.is_empty() {
            continue;
        }
        if len16(dir) > REPORT_FILE_DIR_MAX_CHARS {
            errors.push("a folder in report_file_dirs is too long".into());
            continue;
        }
        if !ABSOLUTE_DIR_RE.is_match(dir) || UNC_RE.is_match(dir) {
            errors.push(format!("\"{}\" is not an absolute folder path", cut16(dir, 80)));
            continue;
        }
        if !out.iter().any(|d| d == dir) {
            out.push(dir.to_owned());
        }
    }
    if out.len() > REPORT_FILE_DIRS_MAX {
        errors.push(format!("at most {REPORT_FILE_DIRS_MAX} folders for report files"));
    }
    out.truncate(REPORT_FILE_DIRS_MAX);
    out
}

fn read_connection_ids(raw: Option<&Value>, errors: &mut Vec<String>) -> Vec<i64> {
    let Some(raw) = raw.filter(|v| !v.is_null()) else { return vec![] };
    let Some(items) = raw.as_array() else {
        errors.push("db_write_connections must be a list".into());
        return vec![];
    };
    let ids: Vec<i64> = items.iter().filter_map(safe_int).filter(|n| *n > 0).collect();
    if ids.len() != items.len() {
        errors.push("db_write_connections must hold connection ids".into());
    }
    let mut unique: Vec<i64> = vec![];
    for id in ids {
        if !unique.contains(&id) {
            unique.push(id);
        }
    }
    if unique.len() > DB_WRITE_CONNECTIONS_MAX {
        errors.push(format!("at most {DB_WRITE_CONNECTIONS_MAX} writable connections"));
    }
    unique.truncate(DB_WRITE_CONNECTIONS_MAX);
    unique
}

fn read_switch(raw: &Map<String, Value>, key: &str, default: bool, errors: &mut Vec<String>) -> bool {
    match raw.get(key) {
        None | Some(Value::Null) => default,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            errors.push(format!("{key} must be true or false"));
            default
        }
    }
}

/// Days before a done or failed report the user never dismissed leaves the waiting counts: a whole number from 0
/// (never) to `REPORT_EXPIRY_DAYS_MAX`, 3 when not set.
fn read_report_expiry(raw: Option<&Value>, errors: &mut Vec<String>) -> i64 {
    use super::report_cleanup::{DEFAULT_REPORT_EXPIRY_DAYS, REPORT_EXPIRY_DAYS_MAX};
    match raw {
        None | Some(Value::Null) => DEFAULT_REPORT_EXPIRY_DAYS,
        Some(v) => match v.as_f64().filter(|n| n.fract() == 0.0 && (0.0..=REPORT_EXPIRY_DAYS_MAX as f64).contains(n)) {
            Some(n) => n as i64,
            None => {
                errors.push(format!("report_expiry_days must be a whole number of days from 0 to {REPORT_EXPIRY_DAYS_MAX}"));
                DEFAULT_REPORT_EXPIRY_DAYS
            }
        },
    }
}

/// How alike two card titles must be, in percent, for the duplicate guard to call them one matter: a whole number from
/// `TITLE_PERCENT_MIN` to `TITLE_PERCENT_MAX`, 25 when not set. The ceiling is what keeps a high number from switching
/// the guard off without the card that turning it off asks for.
fn read_title_percent(raw: Option<&Value>, errors: &mut Vec<String>) -> i64 {
    use super::report_duplicates::{DEFAULT_TITLE_PERCENT, TITLE_PERCENT_MAX, TITLE_PERCENT_MIN};
    match raw {
        None | Some(Value::Null) => DEFAULT_TITLE_PERCENT,
        Some(v) => match v.as_f64().filter(|n| n.fract() == 0.0 && ((TITLE_PERCENT_MIN as f64)..=(TITLE_PERCENT_MAX as f64)).contains(n)) {
            Some(n) => n as i64,
            None => {
                errors.push(format!("duplicate_title_percent must be a whole number from {TITLE_PERCENT_MIN} to {TITLE_PERCENT_MAX}"));
                DEFAULT_TITLE_PERCENT
            }
        },
    }
}

/// `ai_messaging_level`: one of `off`, `assistant`, `managers`; the default when absent.
fn read_ai_messaging_level(raw: Option<&Value>, errors: &mut Vec<String>) -> &'static str {
    use crate::ai_messages::guard::{Level, DEFAULT_LEVEL, LEVELS};
    match raw {
        None | Some(Value::Null) => DEFAULT_LEVEL,
        Some(v) => match Level::parse(v) {
            Some(l) => LEVELS[l as usize],
            None => {
                errors.push("ai_messaging_level must be one of off, assistant, managers".into());
                DEFAULT_LEVEL
            }
        },
    }
}

/// `ai_messaging_per_hour`: a whole number in range; the default when absent.
fn read_ai_messaging_per_hour(raw: Option<&Value>, errors: &mut Vec<String>) -> i64 {
    use crate::ai_messages::guard::{PER_HOUR_DEFAULT, PER_HOUR_MAX, PER_HOUR_MIN};
    match raw {
        None | Some(Value::Null) => PER_HOUR_DEFAULT,
        Some(v) => match v.as_f64().filter(|n| n.fract() == 0.0 && ((PER_HOUR_MIN as f64)..=(PER_HOUR_MAX as f64)).contains(n)) {
            Some(n) => n as i64,
            None => {
                errors.push(format!("ai_messaging_per_hour must be a whole number from {PER_HOUR_MIN} to {PER_HOUR_MAX}"));
                PER_HOUR_DEFAULT
            }
        },
    }
}

/// A whole number from `min` to `max` under `key`; `default` when absent, and an error when it is anything else.
fn read_whole(raw: &Map<String, Value>, key: &str, (min, max, default): (i64, i64, i64), errors: &mut Vec<String>) -> i64 {
    match raw.get(key) {
        None | Some(Value::Null) => default,
        Some(v) => match v.as_f64().filter(|n| n.fract() == 0.0 && ((min as f64)..=(max as f64)).contains(n)) {
            Some(n) => n as i64,
            None => {
                errors.push(format!("{key} must be a whole number from {min} to {max}"));
                default
            }
        },
    }
}

fn read_main_session(raw: &Value) -> Value {
    let Some(raw) = record(raw) else { return Value::Null };
    match (raw.get("provider_id").and_then(Value::as_str), raw.get("session_id").and_then(Value::as_str)) {
        (Some("claude"), Some(id)) if ID_RE.is_match(id) => json!({"provider_id":"claude","session_id":id}),
        _ => Value::Null,
    }
}

/// Settings from outside (a request body, a stored row), checked and normalised. Never fails: the problems
/// found come back beside what was valid. Ids of servers are kept when well formed; the caller names the rest.
pub fn read(raw: &Value) -> (Value, Vec<String>) {
    let mut errors: Vec<String> = vec![];
    let Some(raw) = record(raw) else {
        let (empty, _) = read(&json!({}));
        return (empty, vec!["settings must be an object".into()]);
    };

    let mut default_provider = Value::Null;
    match raw.get("default_provider") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) if s.is_empty() => {}
        Some(Value::String(s)) if PROVIDER_ID_RE.is_match(s) => default_provider = json!(s),
        Some(_) => errors.push("default_provider is not a provider id".into()),
    }

    let mut instructions = String::new();
    if let Some(v) = raw.get("instructions").filter(|v| !v.is_null()) {
        match v.as_str() {
            None => errors.push("instructions must be text".into()),
            Some(s) => {
                instructions = js_trim(s).to_owned();
                if len16(&instructions) > INSTRUCTIONS_MAX_CHARS {
                    errors.push(format!("instructions must be at most {INSTRUCTIONS_MAX_CHARS} characters"));
                    instructions = cut16(&instructions, INSTRUCTIONS_MAX_CHARS);
                }
            }
        }
    }

    let mut servers: Vec<Value> = vec![];
    match raw.get("mcp_servers") {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            if items.len() > MAX_SERVERS {
                errors.push(format!("at most {MAX_SERVERS} MCP servers"));
            }
            let mut seen = std::collections::HashSet::new();
            for (i, item) in items.iter().take(MAX_SERVERS).enumerate() {
                let Some(server) = read_server(item, i, &mut errors) else { continue };
                let name = server["name"].as_str().unwrap();
                if !seen.insert(fold_name(name)) {
                    errors.push(format!("Two MCP servers are named \"{name}\""));
                    continue;
                }
                servers.push(server);
            }
        }
        Some(_) => errors.push("mcp_servers must be a list".into()),
    }

    let mut manager_mode = json!("default");
    if let Some(v) = raw.get("manager_default_mode").filter(|v| !v.is_null()) {
        if v.as_str().is_some_and(|s| MANAGER_MODES.contains(&s)) {
            manager_mode = v.clone();
        } else {
            errors.push(format!("manager_default_mode must be one of {}", MANAGER_MODES.join(", ")));
        }
    }

    let mut manager_template = String::new();
    if let Some(v) = raw.get("manager_template").filter(|v| !v.is_null()) {
        match v.as_str() {
            None => errors.push("manager_template must be text".into()),
            Some(s) if s.len() > TEMPLATE_MAX_BYTES => errors.push(format!("manager_template must be at most {} KB", TEMPLATE_MAX_BYTES / 1024)),
            Some(s) => manager_template = s.to_owned(),
        }
    }

    let restart_news = read_switch(raw, "restart_news", true, &mut errors);
    let waiting_task_reminders = read_switch(raw, "waiting_task_reminders", true, &mut errors);
    let rule_changes_need_approval = read_switch(raw, "rule_changes_need_approval", true, &mut errors);
    let auto_readonly = read_switch(raw, "auto_readonly_commands", true, &mut errors);
    let act_on_own = read_switch(raw, "act_on_own", false, &mut errors);
    let card_button_ai = read_switch(raw, "card_button_ai", true, &mut errors);
    let card_weekly_stats = read_switch(raw, "card_weekly_stats", false, &mut errors);
    let card_queue = read_switch(raw, "card_queue", false, &mut errors);
    let card_lint = read_switch(raw, "card_lint", true, &mut errors);
    let report_expiry_days = read_report_expiry(raw.get("report_expiry_days"), &mut errors);
    let duplicate_card_guard = read_switch(raw, "duplicate_card_guard", true, &mut errors);
    let duplicate_title_percent = read_title_percent(raw.get("duplicate_title_percent"), &mut errors);
    let unattended_budget = read_switch(raw, "unattended_budget", crate::collab::assistant_guards::UNATTENDED_BUDGET_DEFAULT_ON, &mut errors);
    // Full mode asking less, each the user's own choice (`full_mode_options`): off unless switched on.
    let full_mode_uncapped = read_switch(raw, super::full_mode_options::UNCAPPED, false, &mut errors);
    let full_mode_escalation = read_switch(raw, super::full_mode_options::ESCALATION, false, &mut errors);
    let telegram_script_approval = read_switch(raw, super::full_mode_options::TELEGRAM_SCRIPTS, false, &mut errors);
    let ai_messaging_level = read_ai_messaging_level(raw.get(crate::ai_messages::guard::LEVEL_KEY), &mut errors);
    let ai_messaging_per_hour = read_ai_messaging_per_hour(raw.get(crate::ai_messages::guard::PER_HOUR_KEY), &mut errors);
    // The loop guard between two AI chats (`ai_messages::pairs`).
    let (ai_pair_cap, ai_pair_cap_assistant, ai_pair_reopen_minutes) = {
        use crate::ai_messages::pairs as p;
        (
            read_whole(raw, p::CAP_KEY, (p::CAP_MIN, p::CAP_MAX, p::CAP_DEFAULT), &mut errors),
            read_whole(raw, p::CAP_ASSISTANT_KEY, (p::CAP_MIN, p::CAP_MAX, p::CAP_ASSISTANT_DEFAULT), &mut errors),
            read_whole(raw, p::REOPEN_KEY, (0, p::REOPEN_MAX, p::REOPEN_DEFAULT), &mut errors),
        )
    };

    let timezone = read_time_zone(raw.get("timezone"), "timezone", &mut errors);
    // A second clock the Assistant's `Now:` line also shows (ppm/404); unset for everyone who did not ask for one.
    let timezone_secondary = read_time_zone(raw.get("timezone_secondary"), "timezone_secondary", &mut errors);
    let watched_machines = read_watched_machines(raw.get("watched_machines"), &mut errors);
    let permission_mode = match raw.get("permission_mode") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s == "full" || s == "ask" => Some(s.clone()),
        Some(_) => {
            errors.push("permission_mode must be one of full, ask".into());
            None
        }
    };
    let db_write = read_connection_ids(raw.get("db_write_connections"), &mut errors);
    let mut settings_tools = None;
    if let Some(v) = raw.get("settings_tools").filter(|v| !v.is_null()) {
        match v.as_bool() {
            Some(b) => settings_tools = Some(b),
            None => errors.push("settings_tools must be true or false".into()),
        }
    }

    let providers = read_providers(raw.get("providers"), &mut errors);
    let persona = read_persona(raw.get("persona"), &mut errors);
    let quiet_hours = read_quiet_hours(raw.get("quiet_hours"), &mut errors);
    let digest = read_digest(raw.get("digest"), &mut errors);
    let report_dirs = read_report_dirs(raw.get("report_file_dirs"), &mut errors);

    let mut value = json!({
        "default_provider": default_provider, "providers": providers, "instructions": instructions, "persona": persona,
        "mcp_servers": servers, "manager_default_mode": manager_mode, "manager_template": manager_template,
        "quiet_hours": quiet_hours, "digest": digest, "restart_news": restart_news, "waiting_task_reminders": waiting_task_reminders,
        "rule_changes_need_approval": rule_changes_need_approval, "auto_readonly_commands": auto_readonly,
        "act_on_own": act_on_own, "db_write_connections": db_write, "report_file_dirs": report_dirs,
        "card_button_ai": card_button_ai, "card_weekly_stats": card_weekly_stats, "card_queue": card_queue, "card_lint": card_lint, "report_expiry_days": report_expiry_days,
        "duplicate_card_guard": duplicate_card_guard, "duplicate_title_percent": duplicate_title_percent,
        "unattended_budget": unattended_budget,
        "ai_messaging_level": ai_messaging_level, "ai_messaging_per_hour": ai_messaging_per_hour,
        "ai_pair_cap": ai_pair_cap, "ai_pair_cap_assistant": ai_pair_cap_assistant, "ai_pair_reopen_minutes": ai_pair_reopen_minutes,
        "full_mode_uncapped": full_mode_uncapped, "full_mode_escalation": full_mode_escalation,
        "telegram_script_approval": telegram_script_approval,
    });
    if let Some(v) = raw.get("main_session") {
        value["main_session"] = read_main_session(v);
    }
    if let Some(z) = timezone {
        value["timezone"] = json!(z);
    }
    if let Some(z) = timezone_secondary {
        value["timezone_secondary"] = json!(z);
    }
    if let Some(m) = watched_machines {
        value["watched_machines"] = json!(m);
    }
    if let Some(m) = permission_mode {
        value["permission_mode"] = json!(m);
    }
    if let Some(b) = settings_tools {
        value["settings_tools"] = json!(b);
    }
    (value, errors)
}

/// The settings with every env and header value blanked, for a browser. The keys stay.
pub fn mask(settings: &mut Value) {
    for server in settings["mcp_servers"].as_array_mut().into_iter().flatten() {
        let field = if server["transport"] == "stdio" { "env" } else { "headers" };
        if let Some(pairs) = server[field].as_object_mut() {
            for v in pairs.values_mut() {
                *v = json!("");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn errors_of(v: Value) -> Vec<String> {
        read(&v).1
    }

    #[test]
    fn names_follow_the_reference_rules() {
        assert_eq!(name_error("").as_deref(), Some("Name is required"));
        assert_eq!(name_error("a__b").as_deref(), Some("Name cannot contain two underscores in a row"));
        assert_eq!(name_error("PPM_Assistant_").as_deref(), Some("\"PPM_Assistant_\" is the Assistant's own tool server"));
        assert_eq!(name_error("ppm-sessions-").as_deref(), Some("\"ppm-sessions-\" is PPM's session tool server"));
        assert!(name_error("local-tools").is_none());
        assert!(name_error(&"a".repeat(49)).unwrap().contains("at most 48"));
    }

    #[test]
    fn errors_come_in_the_reference_order() {
        let e = errors_of(json!({"default_provider":"a b","instructions":3,"restart_news":"x","quiet_hours":{"start":"9"},"digest":[]}));
        assert_eq!(e, [
            "default_provider is not a provider id", "instructions must be text", "restart_news must be true or false",
            "quiet_hours.start must be a time as HH:MM", "digest must be an object",
        ]);
        assert_eq!(errors_of(json!([])), ["settings must be an object"]);
    }

    #[test]
    fn servers_are_checked_per_transport() {
        let e = errors_of(json!({"mcp_servers":[
            {"name":"a","transport":"stdio","command":""},
            {"name":"b","transport":"http","url":"ftp://x"},
            {"name":"c","transport":"http","url":"https://x","headers":{"X-A":"a\nb","bad key":"v"}},
            {"name":"d","transport":"pipe"},
        ]}));
        assert_eq!(e, [
            "MCP server \"a\": command is required",
            "MCP server \"b\": URL must be an http:// or https:// address",
            "MCP server \"c\": X-A cannot contain a line break",
            "MCP server \"c\": \"bad key\" is not a valid header name",
            "MCP server \"d\": transport must be stdio or http",
        ]);
        let twice = errors_of(json!({"mcp_servers":[
            {"name":"x","transport":"stdio","command":"x"},
            {"name":"X","transport":"stdio","command":"x"},
            {"name":"x_","transport":"stdio","command":"x"},
        ]}));
        assert_eq!(twice, ["Two MCP servers are named \"X\""]);
    }

    #[test]
    fn a_stored_row_is_normalised_and_masked() {
        let (mut value, errors) = read(&json!({
            "providers":{"claude":{"model":"  opus  ","effort":"max"},"x":{}},
            "persona":{"name":" Mi\u{2028}Bot ","address_forms":[{"user":"anh"}]},
            "mcp_servers":[{"id":"abc","name":"t","transport":"stdio","command":"run","env":{"K":"secret"}}],
            "db_write_connections":[3,3,"x",2.0],
            "report_file_dirs":["/a","/a","//unc","rel"],
            "main_session":{"provider_id":"claude","session_id":"s-1"},
        }));
        assert_eq!(value["providers"], json!({"claude":{"model":"opus","effort":"max"}}));
        assert_eq!(value["persona"]["name"], "Mi Bot");
        assert_eq!(value["db_write_connections"], json!([3, 2]));
        assert_eq!(value["report_file_dirs"], json!(["/a"]));
        assert_eq!(value["main_session"]["session_id"], "s-1");
        assert!(errors.iter().any(|e| e.contains("db_write_connections must hold")));
        mask(&mut value);
        assert_eq!(value["mcp_servers"][0]["env"], json!({"K":""}));
    }

    #[test]
    fn length_counts_utf16_like_the_reference() {
        let wide = "😀".repeat(4001);
        assert_eq!(len16(&wide), 8002);
        assert_eq!(errors_of(json!({"instructions":wide})), ["instructions must be at most 8000 characters"]);
        assert_eq!(errors_of(json!({"instructions":"😀".repeat(4000)})), Vec::<String>::new());
    }
}
