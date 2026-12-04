//! Slice (d) Family 6b — `ppm system` (`system-cmd*.ts`, `b22b8718`): the Task Manager and the
//! Services page from a terminal, through the running PPM's own routes and guards. There is no
//! fallback in this process: the process table and the guards' knowledge of what is PPM's live in
//! the server, so with no server the command stops and says so.
//!
//! Reading the process table subscribes to the metrics stream for a moment (`fresh_snapshot`) and
//! ends that subscription before printing. `kill` and `signal` send the start time they just read
//! for the pid, so the server refuses a pid that has since been reused.
//!
//! Not reproduced: the locale. `toLocaleString()` in Bun follows `LANG`; numbers and dates here are
//! always en-US (`1,234.5`, `12/4/2026, 10:09:31 AM`), the local time zone excepted.

use super::{
    cmdr::{Cmd, Matches},
    ext::js_stringify,
    fail, js_field, js_number_string, js_trim, js_str_to_number, js_to_number, js_truthy, js_value_string, json_number,
    ppm_api_request_with,
    sse::read_sse_event,
    table::print_table,
    ReqOpts, C_DIM, C_GREEN, C_RESET, C_YELLOW,
};
use crate::cli::{
    client::{in_ai_chat, CliClient, ClientError},
    http_loopback::LoopbackStream,
};
use serde_json::{json, Map, Value};
use std::time::Duration;

const SYSTEM_SERVER_ONLY: &str = "The Task Manager and the Services page live in the running PPM.";
const EXPECT_NAME_REQUIRED: &str =
    "From an AI chat, pass --expect-name <name> (as `ppm system processes` shows it), so the approved command says what it ends.";
const PROCESS_SIGNALS: [&str; 8] = ["TERM", "KILL", "STOP", "CONT", "HUP", "INT", "USR1", "USR2"];
const SERVICE_ACTIONS: [&str; 5] = ["start", "stop", "restart", "enable", "disable"];
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// A full tier's first tick can include starting the Windows collector, which takes seconds.
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) fn family() -> Cmd {
    Cmd::new("system", "This machine's processes and services, through PPM's Task Manager")
        .sub(
            Cmd::new(
                "processes",
                "List running processes (CPU is measured between two samples, so --sort cpu takes a few seconds)",
            )
            .opt_default("--sort <key>", "cpu or mem", "\"mem\"")
            .opt_default("-n, --limit <count>", "How many rows", "\"20\"")
            .opt("--filter <text>", "Only processes whose pid, name or command line matches")
            .opt("--json", "Print JSON"),
        )
        .sub(Cmd::new("process <pid>", "Show one process: command line, folder, user, state").opt("--json", "Print JSON"))
        .sub(
            Cmd::new("kill <pid>", "End a process: TERM, then KILL after a grace period (--force: KILL at once)")
                .opt("--force", "Send KILL straight away")
                .opt("--tree", "End its child processes too")
                .opt("--expect-name <name>", "Refuse unless the process has this name (required from an AI chat)"),
        )
        .sub(
            Cmd::new(
                "signal <pid> <signal>",
                &format!("Send a signal to a process: {} (Windows: TERM, KILL)", PROCESS_SIGNALS.join(", ")),
            )
            .opt("--tree", "Signal its child processes too")
            .opt("--expect-name <name>", "Refuse unless the process has this name (required from an AI chat)"),
        )
        .sub(
            Cmd::new("resources", "CPU, memory and swap of this machine right now (takes a few seconds to measure CPU)")
                .opt("--json", "Print JSON"),
        )
        .sub(
            Cmd::new("services", "List services (systemd units, launchd jobs, Windows services)")
                .opt("--user", "Only the user's own")
                .opt("--system", "Only the machine's")
                .opt("--filter <text>", "Only names or descriptions containing this")
                .opt("--json", "Print JSON"),
        )
        .sub(
            Cmd::new(
                "service <nameOrAction> [name]",
                &format!(
                    "Show a service, or run {} on it: `service <name>`, `service stop <name>`",
                    SERVICE_ACTIONS.join("|")
                ),
            )
            .opt("--user", "The user's own service rather than the machine's")
            .opt("--log", "Print its recent log lines too")
            .opt("--json", "Print JSON"),
        )
}

// =========================================================================
// JavaScript text helpers
// =========================================================================

/// `x.toFixed(digits)`: the larger neighbour on an exact tie, where Rust's formatter takes the even one.
fn to_fixed(x: f64, digits: usize) -> String {
    if !x.is_finite() {
        return js_number_string(x);
    }
    if x < 0.0 {
        let text = to_fixed(-x, digits);
        // `(-0.04).toFixed(1)` is "-0.0": the sign is kept whatever the digits say.
        return format!("-{text}");
    }
    let wide = format!("{x:.60}");
    let frac = wide.split('.').nth(1).unwrap_or("");
    let tie = frac.as_bytes().get(digits) == Some(&b'5') && frac[digits + 1..].bytes().all(|b| b == b'0');
    let x = if tie { f64::from_bits(x.to_bits() + 1) } else { x };
    format!("{x:.digits$}")
}

/// `n.toLocaleString()` in en-US: groups of three, at most three decimals, a tie rounded up.
fn to_locale_string(n: f64) -> String {
    if n.is_nan() {
        return "NaN".to_owned();
    }
    if n.is_infinite() {
        return if n > 0.0 { "∞" } else { "-∞" }.to_owned();
    }
    let negative = n < 0.0 || (n == 0.0 && n.is_sign_negative());
    // ICU rounds the shortest decimal that reads back as `n` (1.0005 → "1.001", though the double is
    // a hair under), not the double's exact value: expand the shortest digits, and the digit at the
    // fourth decimal decides.
    let sci = format!("{:e}", n.abs());
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let shortest: String = mantissa.chars().filter(|c| *c != '.').collect();
    let point = exp.parse::<i64>().unwrap_or(0) + 1;
    let (whole, frac) = if point <= 0 {
        ("0".to_owned(), format!("{}{shortest}", "0".repeat(point.unsigned_abs() as usize)))
    } else if point as usize >= shortest.len() {
        (format!("{shortest}{}", "0".repeat(point as usize - shortest.len())), String::new())
    } else {
        (shortest[..point as usize].to_owned(), shortest[point as usize..].to_owned())
    };
    let frac = format!("{frac:0<4}");
    let mut digits: Vec<u8> = whole.bytes().chain(frac.bytes().take(3)).map(|b| b - b'0').collect();
    if frac.as_bytes().get(3).is_some_and(|b| *b >= b'5') {
        let mut i = digits.len();
        loop {
            if i == 0 {
                digits.insert(0, 1);
                break;
            }
            i -= 1;
            if digits[i] == 9 {
                digits[i] = 0;
            } else {
                digits[i] += 1;
                break;
            }
        }
    }
    let split = digits.len() - 3;
    let int_part: String = digits[..split].iter().map(|d| (d + b'0') as char).collect();
    let mut decimals: String = digits[split..].iter().map(|d| (d + b'0') as char).collect();
    while decimals.ends_with('0') {
        decimals.pop();
    }
    let mut grouped = String::new();
    for (i, c) in int_part.chars().enumerate() {
        if i > 0 && (int_part.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(c);
    }
    let sign = if negative { "-" } else { "" };
    if decimals.is_empty() {
        format!("{sign}{grouped}")
    } else {
        format!("{sign}{grouped}.{decimals}")
    }
}

/// `new Date(value).toLocaleString()` in en-US, in the local time zone.
fn date_to_locale_string(value: &Value) -> String {
    use chrono::{Datelike, Local, TimeZone, Timelike};
    let millis = match value {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::Bool(b) => f64::from(u8::from(*b)),
        Value::String(s) => match chrono::DateTime::parse_from_rfc3339(s) {
            Ok(d) => d.timestamp_millis() as f64,
            Err(_) => f64::NAN,
        },
        _ => f64::NAN,
    };
    if !millis.is_finite() || millis.abs() > 8.64e15 {
        return "Invalid Date".to_owned();
    }
    let Some(utc) = chrono::DateTime::from_timestamp_millis(millis.trunc() as i64) else {
        return "Invalid Date".to_owned();
    };
    let local = Local.from_utc_datetime(&utc.naive_utc());
    let hour = local.hour();
    let (h12, ampm) = match hour {
        0 => (12, "AM"),
        1..=11 => (hour, "AM"),
        12 => (12, "PM"),
        _ => (hour - 12, "PM"),
    };
    format!(
        "{}/{}/{}, {}:{:02}:{:02} {}",
        local.month(),
        local.day(),
        local.year(),
        h12,
        local.minute(),
        local.second(),
        ampm
    )
}

/// `text.length > max ? `${text.slice(0, max - 1)}…` : text`, counting UTF-16 code units.
fn shorten(text: &str, max: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() > max {
        format!("{}…", String::from_utf16_lossy(&units[..max - 1]))
    } else {
        text.to_owned()
    }
}

/// `label.padEnd(11)` then the value, `—` for null (a value that is `undefined` is not printed).
fn detail_line(label: &str, value: Option<&Value>) -> Option<String> {
    let text = match value {
        None => return None,
        Some(Value::Null) => "—".to_owned(),
        Some(v) => js_value_string(v),
    };
    Some(format!("{label:<11}{text}"))
}

/// `positiveInt` / `pidOf`: ASCII digits only, a whole number above zero.
fn positive_int(raw: &str, what: &str) -> f64 {
    let n = js_str_to_number(raw);
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) || !n.is_finite() || n.fract() != 0.0 || n <= 0.0 {
        fail(&format!("{what} must be a positive integer"));
    }
    n
}

fn parse_signal(raw: &str) -> &'static str {
    let upper = js_trim(raw).to_uppercase();
    let name = upper.strip_prefix("SIG").unwrap_or(&upper);
    match PROCESS_SIGNALS.iter().find(|s| **s == name) {
        Some(s) => s,
        None => fail(&format!("Signal must be one of {}", PROCESS_SIGNALS.join(", "))),
    }
}

// =========================================================================
// Rows
// =========================================================================

/// Stable insertion sort with a JavaScript comparator: `Array.prototype.sort` takes a NaN as 0,
/// which no total order can promise, so the standard sort is not safe to hand it.
fn js_sort_by(items: &mut Vec<Value>, compare: impl Fn(&Value, &Value) -> f64) {
    for i in 1..items.len() {
        let mut j = i;
        while j > 0 && compare(&items[j - 1], &items[j]) > 0.0 {
            items.swap(j - 1, j);
            j -= 1;
        }
    }
}

/// Rows matching `filter` (a pid, or text in the name or command line), sorted, at most `limit`.
fn pick_processes(rows: &[Value], sort_cpu: bool, limit: f64, filter: Option<&str>) -> Vec<Value> {
    let needle = filter.map(|f| js_trim(f).to_lowercase()).filter(|n| !n.is_empty());
    let text = |p: &Value, key: &str| p.get(key).and_then(Value::as_str).unwrap_or_default().to_lowercase();
    let mut matching: Vec<Value> = match &needle {
        Some(needle) => rows
            .iter()
            .filter(|p| {
                js_field(p, "pid") == *needle || text(p, "name").contains(needle.as_str()) || text(p, "command").contains(needle.as_str())
            })
            .cloned()
            .collect(),
        None => rows.to_vec(),
    };
    let num = |p: &Value, key: &str| js_to_number(p.get(key));
    js_sort_by(&mut matching, |a, b| {
        let (first, second) = if sort_cpu { ("cpu", "ramMB") } else { ("ramMB", "cpu") };
        let d = num(b, first) - num(a, first);
        let d = if d != 0.0 && !d.is_nan() { d } else { num(b, second) - num(a, second) };
        if d.is_nan() {
            0.0
        } else {
            d
        }
    });
    matching.truncate(if limit >= matching.len() as f64 { matching.len() } else { limit as usize });
    matching
}

fn scope_filter(user: bool, system: bool) -> Option<&'static str> {
    match (user, system) {
        (true, false) => Some("user"),
        (false, true) => Some("system"),
        _ => None,
    }
}

fn pick_services(rows: &[Value], scope: Option<&str>, filter: Option<&str>) -> Vec<Value> {
    let needle = filter.map(|f| js_trim(f).to_lowercase()).filter(|n| !n.is_empty());
    let text = |s: &Value, key: &str| s.get(key).and_then(Value::as_str).unwrap_or_default().to_lowercase();
    rows.iter()
        .filter(|s| scope.is_none_or(|sc| s.get("scope").and_then(Value::as_str) == Some(sc)))
        .filter(|s| needle.as_ref().is_none_or(|n| text(s, "unit").contains(n.as_str()) || text(s, "description").contains(n.as_str())))
        .cloned()
        .collect()
}

/// `s.subState ? `${s.activeState} (${s.subState})` : s.activeState`.
fn state_of(s: &Value) -> String {
    if js_truthy(&s["subState"]) {
        format!("{} ({})", js_field(s, "activeState"), js_field(s, "subState"))
    } else {
        js_field(s, "activeState")
    }
}

/// `s.unitFileState ?? (s.enabled ? "enabled" : "—")`.
fn at_boot(s: &Value) -> String {
    match s.get("unitFileState") {
        None | Some(Value::Null) => if js_truthy(&s["enabled"]) { "enabled" } else { "—" }.to_owned(),
        Some(v) => js_value_string(v),
    }
}

fn process_table_rows(rows: &[Value], cpu_measured: bool) -> Vec<Vec<String>> {
    rows.iter()
        .map(|p| {
            let mut name = js_field(p, "name");
            if js_truthy(&p["protected"]) {
                name.push_str(" *");
            }
            let mut row = vec![js_field(p, "pid"), name];
            if cpu_measured {
                row.push(to_fixed(js_to_number(p.get("cpu")), 1));
            }
            row.push(to_fixed(js_to_number(p.get("ramMB")), 0));
            row.push(shorten(&js_field(p, "command"), 60));
            row
        })
        .collect()
}

fn service_table_rows(rows: &[Value]) -> Vec<Vec<String>> {
    rows.iter()
        .map(|s| {
            vec![
                js_field(s, "unit"),
                js_field(s, "scope"),
                state_of(s),
                at_boot(s),
                if js_truthy(&s["mainPid"]) { js_field(s, "mainPid") } else { String::new() },
            ]
        })
        .collect()
}

// =========================================================================
// Printing
// =========================================================================

fn resource_lines(snapshot: &Value) -> Vec<String> {
    let (cpu, mem) = (&snapshot["system"]["cpu"], &snapshot["system"]["mem"]);
    let n = |v: &Value, key: &str| js_to_number(v.get(key));
    let cores = cpu.get("cores").and_then(Value::as_array).map_or(0, Vec::len);
    let mut lines = vec![
        format!("CPU     {}%  ({} cores, {})", to_fixed(n(cpu, "total"), 1), cores, js_field(cpu, "model")),
        format!(
            "Memory  {} / {} MB  ({}%)",
            to_locale_string(n(mem, "usedMB")),
            to_locale_string(n(mem, "totalMB")),
            to_fixed(n(mem, "percent"), 1)
        ),
    ];
    if js_truthy(&mem["swapTotalMB"]) {
        let used = match mem.get("swapUsedMB") {
            None | Some(Value::Null) => 0.0,
            Some(v) => js_to_number(Some(v)),
        };
        lines.push(format!("Swap    {} / {} MB", to_locale_string(used), to_locale_string(n(mem, "swapTotalMB"))));
    }
    if let Some(up) = cpu.get("uptimeSec").filter(|v| !v.is_null()) {
        lines.push(format!("Uptime  {} h", to_fixed(js_to_number(Some(up)) / 3600.0, 1)));
    }
    for w in snapshot["warnings"].as_array().map(Vec::as_slice).unwrap_or_default() {
        lines.push(format!("{C_YELLOW}! {}{C_RESET}", js_value_string(w)));
    }
    lines
}

fn process_detail_lines(d: &Value) -> Vec<String> {
    let started = match d.get("startedAt") {
        Some(v) if js_truthy(v) => Some(Value::String(date_to_locale_string(v))),
        _ => Some(Value::Null),
    };
    let rows: [(&str, Option<Value>); 12] = [
        ("PID", d.get("pid").cloned()),
        ("Parent", d.get("ppid").cloned()),
        ("Name", d.get("name").cloned()),
        ("Started", started),
        ("User", d.get("user").cloned()),
        ("State", d.get("state").cloned()),
        ("Threads", d.get("threads").cloned()),
        ("Nice", d.get("nice").cloned()),
        ("Executable", d.get("exe").cloned()),
        ("Folder", d.get("cwd").cloned()),
        ("Cgroup", d.get("cgroup").cloned()),
        ("Command", d.get("command").cloned()),
    ];
    rows.iter().filter_map(|(label, value)| detail_line(label, value.as_ref())).collect()
}

fn service_detail_lines(d: &Value, with_log: bool) -> Vec<String> {
    let state = Value::String(state_of(d));
    let boot = Value::String(at_boot(d));
    let rows: [(&str, Option<&Value>); 9] = [
        ("Name", d.get("unit")),
        ("Scope", d.get("scope")),
        ("About", d.get("description")),
        ("State", Some(&state)),
        ("At boot", Some(&boot)),
        ("Main PID", d.get("mainPid")),
        ("User", d.get("user")),
        ("Defined in", d.get("fragmentPath")),
        ("Last exit", d.get("lastExit")),
    ];
    let mut lines: Vec<String> = rows.iter().filter_map(|(label, value)| detail_line(label, *value)).collect();
    if let Some(refused) = d.get("refused").and_then(Value::as_object) {
        for (action, why) in refused {
            lines.push(format!("{C_DIM}{action}: {}{C_RESET}", js_value_string(why)));
        }
    }
    let logs: &[Value] = d.get("logs").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    if !with_log {
        lines.push(format!("{C_DIM}{} log lines; --log prints them.{C_RESET}", logs.len()));
        return lines;
    }
    for line in logs {
        let stamp = match line.get("ts") {
            Some(ts) if js_truthy(ts) => format!("{}  ", date_to_locale_string(ts)),
            _ => String::new(),
        };
        lines.push(format!("{stamp}{}", js_field(line, "message")));
    }
    lines
}

// =========================================================================
// Requests
// =========================================================================

/// `/api/system<sub>` on the running PPM.
async fn system_request(client: &mut CliClient, method: &str, sub: &str, body: Option<Value>) -> Value {
    let opts = ReqOpts { server_only: Some(SYSTEM_SERVER_ONLY), ..ReqOpts::default() };
    match ppm_api_request_with(client, method, &format!("/system{sub}"), body, REQUEST_TIMEOUT, opts).await {
        Ok(v) => v,
        Err(message) => fail(&message),
    }
}

/// A metrics snapshot taken after this call, through the stream the Task Manager uses. `n` counts
/// fresh frames: rates (CPU) are measured between two ticks, so a figure that needs them asks for
/// the second. The snapshot the server had cached before never counts: it may be hours old. The
/// stream's session is ended on the server before this returns, whatever happened.
async fn fresh_snapshot(client: &mut CliClient, full: bool, n: usize) -> Value {
    let processes = if full { 1 } else { 0 };
    let cached = system_request(client, "GET", &format!("/resources?processes={processes}"), None).await;
    let cached_ts = match cached.get("ts") {
        None | Some(Value::Null) => f64::NEG_INFINITY,
        Some(v) => js_to_number(Some(v)),
    };
    let path = format!("/system/resources/stream?processes={processes}");
    let (head, mut stream) = match client.open_stream(&path, REQUEST_TIMEOUT).await {
        Ok(opened) => opened,
        Err(ClientError::ServerDown(_)) => {
            fail(&format!("{SYSTEM_SERVER_ONLY} Start PPM (`ppm start`) and run this again."))
        }
        Err(other) => fail(&other.to_string()),
    };
    if !(200..300).contains(&head.status) {
        let mut body = Vec::new();
        while let Ok(Some(chunk)) = stream.next_chunk().await {
            body.extend(chunk);
        }
        let error = serde_json::from_slice::<Value>(&body).ok().and_then(|j| match j.get("error") {
            None | Some(Value::Null) => None,
            Some(v) => Some(js_value_string(v)),
        });
        fail(&error.unwrap_or_else(|| format!("HTTP {}", head.status)));
    }
    let result = snapshot_and_release(stream, n, cached_ts, |sid| async move {
        // The server only notices a dropped connection when the lease runs out: end it now.
        let path = format!("/system/resources/stream/{}", super::encode_uri_component(&sid));
        let _ = client.request_raw("DELETE", &path, None, None, Duration::from_secs(30)).await;
    })
    .await;
    match result {
        Ok(snapshot) => snapshot,
        Err(message) => fail(&message),
    }
}

/// The `n`-th snapshot frame newer than `cached_ts`; the stream is let go of and its session
/// released (`release(sid)`, when the stream named one) before this answers, whatever the answer is
/// (`readSseEvent`'s `finally`).
async fn snapshot_and_release<F, Fut>(mut stream: LoopbackStream, n: usize, cached_ts: f64, release: F) -> Result<Value, String>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let read = read_sse_event(&mut stream, "snapshot", n, SNAPSHOT_TIMEOUT, |s| {
        s.get("ts").map(|t| js_to_number(Some(t))).is_some_and(|ts| ts > cached_ts)
    })
    .await;
    drop(stream);
    if let Some(sid) = read.sid {
        release(sid).await;
    }
    read.result
}

/// The body the routes check: the pid, the start time just seen for it, and the caller's claims.
async fn identity_body(client: &mut CliClient, pid: f64, tree: bool, expect_name: Option<&str>) -> (Map<String, Value>, String) {
    if in_ai_chat() && expect_name.is_none_or(|n| js_trim(n).is_empty()) {
        fail(EXPECT_NAME_REQUIRED);
    }
    let snapshot = fresh_snapshot(client, true, 1).await;
    let row = snapshot
        .get("processes")
        .and_then(Value::as_array)
        .and_then(|rows| rows.iter().find(|p| p.get("pid").and_then(Value::as_f64) == Some(pid)));
    let Some(row) = row else {
        fail(&format!("PID {} is not running", js_number_string(pid)));
    };
    let mut body = Map::new();
    body.insert("pid".into(), json_number(pid));
    if let Some(started) = row.get("startedAt") {
        body.insert("startedAt".into(), started.clone());
    }
    body.insert("tree".into(), json!(tree));
    if let Some(name) = expect_name {
        body.insert("expectName".into(), json!(name));
    }
    (body, js_field(row, "name"))
}

fn more(list: &Value, key: &str) -> String {
    let n = list.get(key).and_then(Value::as_array).map_or(0, Vec::len);
    if n > 1 {
        format!(" and {} more", n - 1)
    } else {
        String::new()
    }
}

fn service_path(scope: &str, unit: &str, action: Option<&str>) -> String {
    let mut path = format!("/services/{scope}/{}", super::encode_uri_component(unit));
    if let Some(a) = action {
        path.push('/');
        path.push_str(a);
    }
    path
}

// =========================================================================
// Commands
// =========================================================================

pub(super) async fn run(client: &mut CliClient, m: Matches) {
    match m.path.get(1).map(String::as_str) {
        Some("processes") => processes(client, &m).await,
        Some("process") => {
            let pid = positive_int(m.arg(0).unwrap_or_default(), "PID");
            let details = system_request(client, "GET", &format!("/resources/process/{}", js_number_string(pid)), None).await;
            if m.flag("--json") {
                return println!("{}", js_stringify(&details, Some(2)));
            }
            for line in process_detail_lines(&details) {
                println!("{line}");
            }
        }
        Some("kill") => {
            let pid = positive_int(m.arg(0).unwrap_or_default(), "PID");
            let (body, name) = identity_body(client, pid, m.flag("--tree"), m.value("--expect-name")).await;
            if m.flag("--force") {
                let mut signal = body;
                signal.insert("signal".into(), json!("KILL"));
                let done = system_request(client, "POST", "/resources/signal", Some(Value::Object(signal))).await;
                return println!(
                    "{C_GREEN}✓{C_RESET} Sent KILL to {name} (PID {}){}",
                    js_field(&done, "pid"),
                    more(&done, "signalled")
                );
            }
            let done = system_request(client, "POST", "/resources/kill", Some(Value::Object(body))).await;
            println!("{C_GREEN}✓{C_RESET} Ended {name} (PID {}){}", js_field(&done, "pid"), more(&done, "killed"));
        }
        Some("signal") => {
            let signal = parse_signal(m.arg(1).unwrap_or_default());
            let pid = positive_int(m.arg(0).unwrap_or_default(), "PID");
            let (mut body, name) = identity_body(client, pid, m.flag("--tree"), m.value("--expect-name")).await;
            body.insert("signal".into(), json!(signal));
            let done = system_request(client, "POST", "/resources/signal", Some(Value::Object(body))).await;
            println!(
                "{C_GREEN}✓{C_RESET} Sent {signal} to {name} (PID {}){}",
                js_field(&done, "pid"),
                more(&done, "signalled")
            );
        }
        Some("resources") => {
            let snapshot = fresh_snapshot(client, false, 2).await;
            if m.flag("--json") {
                let mut out = Map::new();
                for key in ["ts", "platform"] {
                    if let Some(v) = snapshot.get(key) {
                        out.insert(key.into(), v.clone());
                    }
                }
                if let Some(system) = snapshot.get("system").and_then(Value::as_object) {
                    for (k, v) in system {
                        out.insert(k.clone(), v.clone());
                    }
                }
                if let Some(w) = snapshot.get("warnings") {
                    out.insert("warnings".into(), w.clone());
                }
                return println!("{}", js_stringify(&Value::Object(out), Some(2)));
            }
            for line in resource_lines(&snapshot) {
                println!("{line}");
            }
        }
        Some("services") => services(client, &m).await,
        Some("service") => service(client, &m).await,
        other => unreachable!("not a system command: {other:?}"),
    }
}

async fn processes(client: &mut CliClient, m: &Matches) {
    let sort = m.value("--sort").unwrap_or("mem");
    if sort != "cpu" && sort != "mem" {
        fail("--sort must be cpu or mem");
    }
    let sort_cpu = sort == "cpu";
    let limit = positive_int(m.value("--limit").unwrap_or("20"), "-n");
    // The first fresh sample has no CPU to show; only a CPU sort waits for the second.
    let snapshot = fresh_snapshot(client, true, if sort_cpu { 2 } else { 1 }).await;
    let all: &[Value] = snapshot.get("processes").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let rows = pick_processes(all, sort_cpu, limit, m.value("--filter"));
    if m.flag("--json") {
        let out = json!({ "sort": sort, "cpuMeasured": sort_cpu, "total": all.len(), "processes": rows });
        return println!("{}", js_stringify(&out, Some(2)));
    }
    let headers: &[&str] = if sort_cpu { &["PID", "Name", "CPU %", "RAM MB", "Command"] } else { &["PID", "Name", "RAM MB", "Command"] };
    print_table(headers, &process_table_rows(&rows, sort_cpu));
    println!(
        "{C_DIM}{} of {} processes. * = PPM refuses to end it.{}{C_RESET}",
        rows.len(),
        all.len(),
        if sort_cpu { "" } else { " Use --sort cpu for CPU." }
    );
}

async fn services(client: &mut CliClient, m: &Matches) {
    let snapshot = system_request(client, "GET", "/services", None).await;
    if !js_truthy(&snapshot["supported"]) {
        let first = snapshot["warnings"].get(0).filter(|w| js_truthy(w)).map(js_value_string);
        fail(&format!(
            "PPM cannot read {} on this machine{}",
            js_field(&snapshot, "manager"),
            first.map(|w| format!(": {w}")).unwrap_or_default()
        ));
    }
    let all: &[Value] = snapshot.get("services").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let rows = pick_services(all, scope_filter(m.flag("--user"), m.flag("--system")), m.value("--filter"));
    if m.flag("--json") {
        let out = json!({ "manager": snapshot["manager"], "services": rows, "warnings": snapshot["warnings"] });
        return println!("{}", js_stringify(&out, Some(2)));
    }
    print_table(&["Name", "Scope", "State", "At boot", "PID"], &service_table_rows(&rows));
    for w in snapshot["warnings"].as_array().map(Vec::as_slice).unwrap_or_default() {
        println!("{C_YELLOW}! {}{C_RESET}", js_value_string(w));
    }
}

async fn service(client: &mut CliClient, m: &Matches) {
    let scope = if m.flag("--user") { "user" } else { "system" };
    let first = m.arg(0).unwrap_or_default();
    let Some(second) = m.arg(1) else {
        let details = system_request(client, "GET", &service_path(scope, first, None), None).await;
        if m.flag("--json") {
            return println!("{}", js_stringify(&details, Some(2)));
        }
        for line in service_detail_lines(&details, m.flag("--log")) {
            println!("{line}");
        }
        return;
    };
    if !SERVICE_ACTIONS.contains(&first) {
        fail(&format!("Action must be one of {}", SERVICE_ACTIONS.join(", ")));
    }
    let done = system_request(client, "POST", &service_path(scope, second, Some(first)), Some(json!({}))).await;
    if m.flag("--json") {
        return println!("{}", js_stringify(&done, Some(2)));
    }
    let note = if js_truthy(&done["note"]) { format!(" — {}", js_field(&done, "note")) } else { String::new() };
    println!("{C_GREEN}✓{C_RESET} {} {}/{}{note}", js_field(&done, "action"), js_field(&done, "scope"), js_field(&done, "unit"));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn procs() -> Vec<Value> {
        vec![
            json!({"pid": 10, "name": "Alpha", "command": "/bin/alpha --x", "cpu": 1.0, "ramMB": 300.0}),
            json!({"pid": 20, "name": "beta", "command": "/bin/beta", "cpu": 5.0, "ramMB": 300.0}),
            json!({"pid": 30, "name": "gamma", "command": "/usr/bin/ALPHA-helper", "cpu": 5.0, "ramMB": 900.0}),
        ]
    }

    fn pids(rows: &[Value]) -> Vec<i64> {
        rows.iter().map(|r| r["pid"].as_i64().unwrap()).collect()
    }

    #[test]
    fn processes_sort_by_the_key_then_the_other_and_keep_input_order_on_ties() {
        assert_eq!(pids(&pick_processes(&procs(), false, 20.0, None)), [30, 20, 10]);
        assert_eq!(pids(&pick_processes(&procs(), true, 20.0, None)), [30, 20, 10]);
        assert_eq!(pids(&pick_processes(&procs(), true, 2.0, None)), [30, 20]);
    }

    #[test]
    fn a_filter_takes_a_pid_or_text_in_the_name_or_command_and_blank_text_is_none() {
        assert_eq!(pids(&pick_processes(&procs(), false, 20.0, Some("alpha"))), [30, 10]);
        assert_eq!(pids(&pick_processes(&procs(), false, 20.0, Some(" 20 "))), [20]);
        assert_eq!(pids(&pick_processes(&procs(), false, 20.0, Some("  "))), [30, 20, 10]);
        assert!(pick_processes(&procs(), false, 20.0, Some("nothing")).is_empty());
    }

    #[test]
    fn services_filter_by_scope_and_by_name_or_description() {
        let rows = vec![
            json!({"unit": "sshd.service", "scope": "system", "description": "OpenSSH"}),
            json!({"unit": "pipewire.service", "scope": "user", "description": "Audio"}),
        ];
        assert_eq!(pick_services(&rows, Some("user"), None).len(), 1);
        assert_eq!(pick_services(&rows, None, Some("OPENSSH")).len(), 1);
        assert_eq!(pick_services(&rows, scope_filter(true, true), None).len(), 2);
        assert_eq!(scope_filter(false, true), Some("system"));
    }

    #[test]
    fn numbers_print_with_grouping_three_decimals_and_a_tie_rounded_up() {
        assert_eq!(to_locale_string(1234567.8915), "1,234,567.892");
        // Measured against Bun: the shortest decimal is rounded, not the double's exact value.
        assert_eq!(to_locale_string(1.0005), "1.001");
        assert_eq!(to_locale_string(2.0005), "2.001");
        assert_eq!(to_locale_string(1.005), "1.005");
        assert_eq!(to_locale_string(0.0015), "0.002");
        assert_eq!(to_locale_string(123456789.12345), "123,456,789.123");
        assert_eq!(to_locale_string(0.0625), "0.063");
        assert_eq!(to_locale_string(999.9996), "1,000");
        assert_eq!(to_locale_string(12.0), "12");
        assert_eq!(to_locale_string(1234.5), "1,234.5");
        assert_eq!(to_locale_string(-1234.5), "-1,234.5");
        assert_eq!(to_locale_string(-0.0), "-0");
        assert_eq!(to_locale_string(f64::NAN), "NaN");
        assert_eq!(to_locale_string(1e21), "1,000,000,000,000,000,000,000");
        assert_eq!(to_fixed(0.25, 1), "0.3");
        assert_eq!(to_fixed(2.5, 0), "3");
        assert_eq!(to_fixed(1234.5678, 1), "1234.6");
    }

    #[test]
    fn a_date_prints_month_day_year_and_a_twelve_hour_clock() {
        let text = date_to_locale_string(&json!(1_796_353_771_000_i64));
        // `M/D/YYYY, h:mm:ss AM`, in whatever zone the test runs in.
        let (date, time) = text.split_once(", ").unwrap();
        assert_eq!(date.split('/').count(), 3, "{text}");
        assert!(time.ends_with(" AM") || time.ends_with(" PM"), "{text}");
        assert_eq!(date_to_locale_string(&json!("nope")), "Invalid Date");
        assert_eq!(date_to_locale_string(&json!(8.64e15 + 1.0)), "Invalid Date");
    }

    #[test]
    fn pids_and_counts_are_whole_numbers_of_ascii_digits() {
        assert_eq!(positive_int("42", "PID"), 42.0);
        assert_eq!(positive_int("100000000000000000000", "PID"), 1e20);
    }

    #[test]
    fn signals_lose_their_sig_prefix_and_case() {
        assert_eq!(parse_signal(" sigterm "), "TERM");
        assert_eq!(parse_signal("usr2"), "USR2");
    }

    #[test]
    fn long_commands_are_cut_at_sixty_units_with_an_ellipsis() {
        assert_eq!(shorten(&"a".repeat(60), 60), "a".repeat(60));
        assert_eq!(shorten(&"a".repeat(61), 60), format!("{}…", "a".repeat(59)));
        // 😀 is two units: slice(0, 59) keeps 58 letters and its first half, which stdout writes as U+FFFD.
        assert_eq!(shorten(&format!("{}😀x", "a".repeat(58)), 60), format!("{}\u{FFFD}…", "a".repeat(58)));
        assert_eq!(shorten(&format!("{}😀", "a".repeat(58)), 60), format!("{}😀", "a".repeat(58)));
    }

    #[test]
    fn the_resources_page_has_a_line_per_figure() {
        let snapshot = json!({
            "system": {
                "cpu": {"total": 12.34, "cores": [1, 2, 3, 4], "model": "Ryzen", "uptimeSec": 7200},
                "mem": {"usedMB": 12345.678, "totalMB": 65536, "percent": 18.8, "swapTotalMB": 8192, "swapUsedMB": 0},
            },
            "warnings": ["slow"],
        });
        let yellow = format!("{C_YELLOW}! slow{C_RESET}");
        assert_eq!(
            resource_lines(&snapshot),
            [
                "CPU     12.3%  (4 cores, Ryzen)",
                "Memory  12,345.678 / 65,536 MB  (18.8%)",
                "Swap    0 / 8,192 MB",
                "Uptime  2.0 h",
                yellow.as_str()
            ]
        );
    }

    #[test]
    fn a_process_page_prints_a_dash_for_null_and_nothing_for_a_missing_field() {
        let lines = process_detail_lines(&json!({"pid": 5, "ppid": 1, "name": "x", "startedAt": null, "user": "me", "state": null}));
        assert_eq!(lines[0], "PID        5");
        assert_eq!(lines[3], "Started    —");
        assert_eq!(lines[5], "State      —");
        assert_eq!(lines.len(), 6);
    }

    #[test]
    fn a_service_page_ends_with_the_log_count_unless_asked_for_the_lines() {
        let d = json!({"unit": "a.service", "scope": "user", "description": "A", "activeState": "active", "subState": "running",
                       "unitFileState": null, "enabled": true, "mainPid": 3, "user": null, "logs": [{"ts": null, "message": "hi"}],
                       "refused": {"stop": "PPM's own"}});
        let lines = service_detail_lines(&d, false);
        assert_eq!(lines[3], "State      active (running)");
        assert_eq!(lines[4], "At boot    enabled");
        assert_eq!(lines[6], "User       —");
        assert_eq!(lines[lines.len() - 2], format!("{C_DIM}stop: PPM's own{C_RESET}"));
        assert_eq!(lines[lines.len() - 1], format!("{C_DIM}1 log lines; --log prints them.{C_RESET}"));
        assert_eq!(service_detail_lines(&d, true).last().unwrap(), "hi");
    }

    #[test]
    fn service_paths_encode_the_unit() {
        assert_eq!(service_path("user", "a b@x.service", Some("stop")), "/services/user/a%20b%40x.service/stop");
    }

    /// A fake PPM: the stream connection sends `chunks` and then stays open; every other connection
    /// is a request whose first line is recorded and answered `{}`.
    async fn fake_stream_server(chunks: Vec<Vec<u8>>) -> (u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut conn, _)) = listener.accept().await else { return };
                let (log, chunks) = (log.clone(), chunks.clone());
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = conn.read(&mut buf).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let line = head.lines().next().unwrap_or_default().to_owned();
                    log.lock().unwrap().push(line.clone());
                    if line.starts_with("GET ") {
                        let _ = conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n").await;
                        for c in chunks {
                            let _ = conn.write_all(format!("{:x}\r\n", c.len()).as_bytes()).await;
                            let _ = conn.write_all(&c).await;
                            let _ = conn.write_all(b"\r\n").await;
                            let _ = conn.flush().await;
                        }
                        // Never ends: the reader must not depend on the stream closing.
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    } else {
                        let _ = conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").await;
                    }
                });
            }
        });
        (port, seen)
    }

    /// The release the command makes: a DELETE of the stream's session on the fake.
    async fn release_on(port: u16, sid: String) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut c = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let path = format!("/api/system/resources/stream/{}", super::super::encode_uri_component(&sid));
        c.write_all(format!("DELETE {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
        let mut sink = Vec::new();
        let _ = c.read_to_end(&mut sink).await;
    }

    async fn open_fake(port: u16) -> LoopbackStream {
        let target = crate::cli::http_loopback::parse_loopback_url(&format!("http://127.0.0.1:{port}")).unwrap();
        let (head, stream) = crate::cli::http_loopback::open_stream(&target, "/api/system/resources/stream", &[], Duration::from_secs(5)).await.unwrap();
        assert_eq!(head.status, 200);
        stream
    }

    #[tokio::test]
    async fn the_session_is_released_before_the_snapshot_is_answered_even_behind_a_bom() {
        for (label, first) in [
            ("plain", "event: session\ndata: {\"sid\":\"s 1\"}\n\n".as_bytes().to_vec()),
            ("bom", [&[0xEF, 0xBB, 0xBF][..], "event: session\ndata: {\"sid\":\"s 1\"}\n\n".as_bytes()].concat()),
        ] {
            let (port, seen) = fake_stream_server(vec![
                first,
                b"event: snapshot\ndata: {\"ts\":1}\n\nevent: snapshot\ndata: {\"ts\":7}\n\n".to_vec(),
            ])
            .await;
            let stream = open_fake(port).await;
            let log = seen.clone();
            let got = snapshot_and_release(stream, 1, 5.0, |sid| async move { release_on(port, sid).await }).await;
            assert_eq!(got, Ok(json!({"ts": 7})), "{label}");
            // The DELETE has already reached the server: it is not racing the answer.
            let lines = log.lock().unwrap().clone();
            assert!(lines.iter().any(|l| l.starts_with("DELETE /api/system/resources/stream/s%201 ")), "{label}: {lines:?}");
        }
    }

    #[tokio::test]
    async fn an_error_frame_still_releases_the_session() {
        let (port, seen) = fake_stream_server(vec![
            "event: session\ndata: {\"sid\":\"e1\"}\n\nevent: error\ndata: {\"error\":\"boom\"}\n\n".as_bytes().to_vec(),
        ])
        .await;
        let stream = open_fake(port).await;
        let got = snapshot_and_release(stream, 1, 0.0, |sid| async move { release_on(port, sid).await }).await;
        assert_eq!(got, Err("boom".to_owned()));
        assert!(seen.lock().unwrap().iter().any(|l| l.starts_with("DELETE /api/system/resources/stream/e1 ")));
    }
}
