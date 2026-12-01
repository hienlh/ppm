//! The browsers' console lines as Logs shows them (`browser-logs.ts`): rows the session trace already keeps, each turned into a
//! record tagged with the browser it came from ("Chrome·Mac").
use super::{
    index::{Entry, MAX_MESSAGE_CHARS, MAX_MORE_LINES, SRC_BROWSER},
    jsutil::{base36, js_len, js_slice},
};
use regex::Regex;
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap},
    path::Path,
    sync::LazyLock,
};

pub struct BrowserRow {
    pub rowid: i64,
    pub trace_id: String,
    pub ts: i64,
    pub ref_id: Option<String>,
    pub kind: String,
    pub payload_json: String,
}

fn level_of(kind: &str) -> u8 {
    match kind {
        "console_debug" => 0,
        "console_warn" | "console_dropped" => 2,
        "console_error" | "browser_error" | "unhandled_rejection" | "render_error" | "chunk_error" => 3,
        "entry_never_ran" => 4,
        _ => 1,
    }
}

static UUID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$").unwrap());

/// `str()` of the reference: a string as it is, nothing for null or missing, anything else as JSON.
fn text_of(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        None | Some(Value::Null) => String::new(),
        Some(other) => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// JavaScript truthiness of a payload field.
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0 && !f.is_nan()).unwrap_or(true),
        _ => true,
    }
}

/// The message and the lines under it, from a row's payload.
fn message_of(kind: &str, p: &Value) -> (String, Vec<String>) {
    let get = |k: &str| p.get(k);
    if kind.starts_with("console_") {
        if let Some(Value::Array(args)) = get("args") {
            let joined = args.iter().map(|a| text_of(Some(a))).collect::<Vec<_>>().join(" ");
            let mut parts = joined.split('\n').map(str::to_string);
            return (parts.next().unwrap_or_default(), parts.collect());
        }
    }
    if kind == "console_dropped" {
        let count = text_of(get("count"));
        return (format!("{} console lines were not kept (too many in a minute)", if count.is_empty() { "Some".to_string() } else { count }), vec![]);
    }
    if kind == "entry_never_ran" {
        let path = text_of(get("path"));
        let failed = if truthy(get("failed")) { format!(" (failed to load: {})", text_of(get("failed"))) } else { String::new() };
        return (format!("The app never started on {}{}", if path.is_empty() { "this page".to_string() } else { path }, failed), vec![]);
    }
    let lead = match kind {
        "unhandled_rejection" => "Unhandled rejection: ",
        "render_error" => "Render error: ",
        "chunk_error" => "A part of the app failed to load: ",
        _ => "",
    };
    let name = match get("name") {
        Some(Value::String(n)) if !n.is_empty() => format!("{n}: "),
        _ => String::new(),
    };
    let message = text_of(get("message"));
    let mut stack: Vec<String> = match get("stack") {
        Some(Value::String(s)) => s.split('\n').map(str::to_string).collect(),
        _ => vec![],
    };
    // A stack usually repeats "Name: message" as its first line.
    if !stack.is_empty() && !message.is_empty() && stack[0].contains(&message) {
        stack.remove(0);
    }
    (format!("{lead}{name}{message}"), stack)
}

struct Agent {
    pattern: &'static str,
    name: &'static str,
}

const BROWSERS: [Agent; 8] = [
    Agent { pattern: r"PPM-(?:Android|macOS)/([0-9]+(?:\.[0-9]+)*)", name: "PPM app" },
    Agent { pattern: r"Edg(?:e|A|iOS)?/([0-9]+)", name: "Edge" },
    Agent { pattern: r"OPR/([0-9]+)", name: "Opera" },
    Agent { pattern: r"SamsungBrowser/([0-9]+)", name: "Samsung Internet" },
    Agent { pattern: r"(?:Firefox|FxiOS)/([0-9]+)", name: "Firefox" },
    Agent { pattern: r"CriOS/([0-9]+)", name: "Chrome" },
    Agent { pattern: r"Chrome/([0-9]+)", name: "Chrome" },
    Agent { pattern: r"Version/([0-9]+)(?:\.[0-9]+)*.*Safari/", name: "Safari" },
];

const SYSTEMS: [(&str, &str); 6] = [
    (r"\b(?:iPhone|iPad|iPod)\b", "iOS"),
    (r"\bAndroid\b", "Android"),
    (r"\bCrOS\b", "ChromeOS"),
    (r"\b(?:Macintosh|Mac OS X)\b", "macOS"),
    (r"\bWindows\b", "Windows"),
    (r"\bLinux\b", "Linux"),
];

static AGENT_RES: LazyLock<Vec<Regex>> = LazyLock::new(|| BROWSERS.iter().map(|b| Regex::new(&format!(r"(?-u:\b){}", b.pattern)).unwrap()).collect());
static SYSTEM_RES: LazyLock<Vec<Regex>> = LazyLock::new(|| SYSTEMS.iter().map(|(p, _)| Regex::new(&p.replace(r"\b", r"(?-u:\b)")).unwrap()).collect());

/// `userAgentTag`: "Chrome·Mac", short enough for the tag column.
pub fn user_agent_tag(ua: &str) -> String {
    let mut browser = "Browser";
    for (re, b) in AGENT_RES.iter().zip(BROWSERS.iter()) {
        if re.is_match(ua) {
            browser = b.name;
            break;
        }
    }
    let os = SYSTEM_RES.iter().zip(SYSTEMS.iter()).find(|(re, _)| re.is_match(ua)).map(|(_, (_, n))| *n).unwrap_or("Unknown OS");
    let short_os = match os {
        "macOS" => "Mac",
        "Unknown OS" => "",
        other => other,
    };
    let short_browser = if browser == "Samsung Internet" { "Samsung" } else { browser };
    if short_os.is_empty() {
        short_browser.to_string()
    } else {
        format!("{short_browser}·{short_os}")
    }
}

/// Tags for every device, made unique when two devices are the same browser on the same system.
pub fn device_tags(device_ids: &[String], agents: &HashMap<String, String>) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut used: HashMap<String, u32> = HashMap::new();
    let unique: BTreeSet<&String> = device_ids.iter().collect();
    for id in unique {
        let base = match agents.get(id) {
            Some(ua) if !ua.is_empty() => user_agent_tag(ua),
            _ => format!("Browser·{}", js_slice(id, 4)),
        };
        let n = used.entry(base.clone()).or_insert(0);
        *n += 1;
        out.insert(id.clone(), if *n == 1 { base } else { format!("{base} {n}") });
    }
    out
}

pub fn device_id_of(row: &BrowserRow) -> String {
    row.trace_id.strip_prefix("browser:").unwrap_or(&row.trace_id).to_string()
}

pub fn browser_entry(row: &BrowserRow, tag: &str) -> Entry {
    let payload: Value = serde_json::from_str(&row.payload_json).ok().filter(Value::is_object).unwrap_or(Value::Object(Default::default()));
    let (mut msg, mut more) = message_of(&row.kind, &payload);
    if js_len(&msg) > MAX_MESSAGE_CHARS {
        msg = format!("{}…", js_slice(&msg, MAX_MESSAGE_CHARS));
    }
    if more.len() > MAX_MORE_LINES {
        let cut = more.len() - MAX_MORE_LINES;
        more.truncate(MAX_MORE_LINES);
        more.push(format!("… {cut} more lines"));
    }
    Entry {
        id: format!("b{}", base36(row.rowid as f64)),
        ts: row.ts as f64,
        lv: level_of(&row.kind),
        src: SRC_BROWSER,
        tag: tag.to_string(),
        msg,
        more: (!more.is_empty()).then_some(more),
        sid: row.ref_id.clone().filter(|r| UUID.is_match(r)),
    }
}

/// Browser rows from `from_ts` on (the newest `limit` of them), oldest first; or, with `after_rowid`, the rows written after it.
pub fn read_rows(home: &Path, from_ts: f64, after_rowid: Option<i64>, limit: i64) -> rusqlite::Result<Vec<BrowserRow>> {
    let db = crate::session_trace::open(home)?;
    let mut sql = String::from("SELECT rowid, trace_id, ts, ref_id, type, payload_json FROM session_events WHERE source = 'browser'");
    let mut args: Vec<i64> = vec![];
    if from_ts > 0.0 {
        sql.push_str(" AND ts >= ?");
        args.push(from_ts as i64);
    }
    if let Some(after) = after_rowid {
        sql.push_str(" AND rowid > ?");
        args.push(after);
    }
    sql.push_str(if after_rowid.is_some() { " ORDER BY rowid LIMIT ?" } else { " ORDER BY ts DESC, rowid DESC LIMIT ?" });
    args.push(limit.max(1));
    let mut stmt = db.prepare(&sql)?;
    let mut rows = stmt
        .query_map(rusqlite::params_from_iter(args.iter()), |r| {
            Ok(BrowserRow { rowid: r.get(0)?, trace_id: r.get(1)?, ts: r.get(2)?, ref_id: r.get(3)?, kind: r.get(4)?, payload_json: r.get(5)? })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if after_rowid.is_none() {
        rows.reverse();
    }
    Ok(rows)
}

pub fn read_devices(home: &Path) -> HashMap<String, String> {
    let Ok(db) = crate::session_trace::open(home) else { return HashMap::new() };
    let Ok(mut stmt) = db.prepare("SELECT device_id, user_agent FROM trace_devices") else { return HashMap::new() };
    stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).map(|rows| rows.flatten().collect()).unwrap_or_default()
}

pub fn last_rowid(home: &Path) -> i64 {
    crate::session_trace::open(home).and_then(|db| db.query_row("SELECT MAX(rowid) FROM session_events", [], |r| r.get::<_, Option<i64>>(0))).ok().flatten().unwrap_or(0)
}

/// Browser rows as entries, each tagged with its device.
pub fn entries(home: &Path, rows: &[BrowserRow]) -> Vec<Entry> {
    let ids: Vec<String> = rows.iter().map(device_id_of).collect();
    let tags = device_tags(&ids, &read_devices(home));
    rows.iter().map(|r| browser_entry(r, tags.get(&device_id_of(r)).map(String::as_str).unwrap_or("Browser"))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_console_call_is_its_arguments_joined_and_a_stack_drops_its_repeated_head() {
        let (m, more) = message_of("console_log", &json!({"args": ["a", 1, {"b": 2}, null]}));
        assert_eq!((m.as_str(), more.len()), ("a 1 {\"b\":2} ", 0));
        let (m, more) = message_of("render_error", &json!({"name": "TypeError", "message": "x is bad", "stack": "TypeError: x is bad\n at f"}));
        assert_eq!((m.as_str(), more), ("Render error: TypeError: x is bad", vec![" at f".to_string()]));
        assert_eq!(message_of("entry_never_ran", &json!({"failed": "main.js"})).0, "The app never started on this page (failed to load: main.js)");
    }

    #[test]
    fn devices_are_named_by_browser_and_system_and_told_apart() {
        let mac = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/154.0.0.0 Safari/537.36";
        assert_eq!(user_agent_tag(mac), "Chrome·Mac");
        assert_eq!(user_agent_tag("PPM-Android/0.9 (Android 17; Pixel)"), "PPM app·Android");
        assert_eq!(user_agent_tag("curl/8"), "Browser");
        let agents: HashMap<String, String> = [("a".to_string(), mac.to_string()), ("b".to_string(), mac.to_string())].into();
        let tags = device_tags(&["b".into(), "a".into(), "c1234567".into()], &agents);
        assert_eq!((tags["a"].as_str(), tags["b"].as_str(), tags["c1234567"].as_str()), ("Chrome·Mac", "Chrome·Mac 2", "Browser·c123"));
    }
}
