//! `ppm logs` CLI command group (`b22b8718:src/cli/commands/logs.ts`, `logs-issues-cmd.ts`):
//! `logs [-n|--tail] [-f|--follow] [-l|--level] [--clear]`,
//! `logs issues [--dismissed] [--json]`, `logs issues analyze [--full]`,
//! `logs issues auto <on|off>`, `logs issues dismiss <id>`,
//! `logs issues undismiss [id|--all]`, `logs report draft <ids...> [--note] [--json]`.

use super::{
    client::{CliClient, CliContext, ClientError},
    print_banner,
};
use chrono::{DateTime, Utc};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use regex::Regex;
use serde_json::{json, Value};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    path::PathBuf,
    sync::OnceLock,
    time::{Duration, Instant},
};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);
const DRAFT_TIMEOUT: Duration = Duration::from_secs(120);
const ANALYZE_WAIT: Duration = Duration::from_secs(5 * 60);
const POLL_INTERVAL: Duration = Duration::from_millis(1500);
const LOGS_ISSUE_REPO: &str = "hienlh/ppm";

const ENCODE_URI_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

pub(crate) const LOG_LEVELS: [&str; 5] = ["debug", "info", "warn", "error", "fatal"];

fn fail(msg: &str) -> ! {
    eprintln!("Error: {msg}");
    std::process::exit(1);
}

fn is_help_flag(args: &[String]) -> bool {
    args.iter().any(|a| a == "-h" || a == "--help")
}

/// ECMAScript `WhiteSpace | LineTerminator` (matches `String.prototype.trim` / `parseInt` leading
/// whitespace: includes `U+FEFF`, excludes `U+0085`).
fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n'
            | '\u{b}'
            | '\u{c}'
            | '\r'
            | ' '
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

/// `"WARN"`, `" warn "` -> `Some("warn")`; anything else -> `None` (`log-levels.ts`).
pub(crate) fn parse_log_level(raw: &str) -> Option<&'static str> {
    let lower = raw.trim_matches(is_js_whitespace).to_ascii_lowercase();
    LOG_LEVELS.iter().copied().find(|&lvl| lvl == lower)
}

fn log_level_rank(level: &str) -> u8 {
    match level {
        "debug" => 10,
        "info" => 20,
        "warn" => 30,
        "error" => 40,
        "fatal" => 50,
        _ => 0,
    }
}

/// Stateful line filter matching `b22b8718:src/shared/log-levels.ts:createLogLineFilter`.
pub(crate) struct LogLineFilter {
    min_rank: u8,
    keep: bool,
}

impl LogLineFilter {
    pub(crate) fn new(min_level: &str) -> Self {
        Self {
            min_rank: log_level_rank(min_level),
            keep: false,
        }
    }

    pub(crate) fn accepts(&mut self, line: &str) -> bool {
        static PREFIX_RE: OnceLock<Regex> = OnceLock::new();
        let re = PREFIX_RE.get_or_init(|| {
            Regex::new(r"^\[[^\]]*\] \[(DEBUG|INFO|WARN|ERROR|FATAL)\] ").unwrap()
        });
        if let Some(caps) = re.captures(line) {
            let lvl = caps[1].to_ascii_lowercase();
            self.keep = log_level_rank(&lvl) >= self.min_rank;
        }
        self.keep
    }
}

pub(crate) fn filter_log_lines<'a>(lines: &[&'a str], min_level: &str) -> Vec<&'a str> {
    let mut filter = LogLineFilter::new(min_level);
    lines
        .iter()
        .copied()
        .filter(|l| filter.accepts(l))
        .collect()
}

/// What `ppm logs` shows. `source`, `since` and `grep` are ppm-rs's own (docs/deviations.md): with any of them the lines
/// are read as records, the way the Logs window reads them.
pub(crate) struct LogsOptions {
    pub(crate) level: Option<&'static str>,
    /// An area of `logs::index::SOURCES`; `None` is every area.
    pub(crate) source: Option<u8>,
    /// Epoch ms: records from this time on.
    pub(crate) since: Option<i64>,
    /// Literal text, any case, anywhere in a record.
    pub(crate) grep: Option<String>,
    pub(crate) tail: String,
}

impl LogsOptions {
    fn reads_records(&self) -> bool {
        self.source.is_some() || self.since.is_some() || self.grep.is_some()
    }
}

/// `--source`: an area of `ppm.log` as the Logs window names it, or `all`.
pub(crate) fn parse_source(raw: &str) -> Result<Option<u8>, String> {
    use crate::logs::index::{SOURCES, SRC_BROWSER};
    let name = raw.trim_matches(is_js_whitespace).to_ascii_lowercase();
    if name == "all" {
        return Ok(None);
    }
    let areas: Vec<&str> = SOURCES.iter().copied().filter(|s| *s != SOURCES[SRC_BROWSER as usize]).collect();
    if name == SOURCES[SRC_BROWSER as usize] {
        return Err("The browsers' console is not in ppm.log; an AI chat reads it with ppm_logs_search (source browser).".into());
    }
    match SOURCES.iter().position(|s| *s == name) {
        Some(i) => Ok(Some(i as u8)),
        None => Err(format!("Unknown source \"{raw}\". Use one of: all, {}.", areas.join(", "))),
    }
}

/// `--since`: an ISO 8601 time (`2026-12-09T08:00:00+07:00`) or an age before `now` (`45s`, `30m`, `2h`, `1d`).
pub(crate) fn parse_since(raw: &str, now: i64) -> Result<i64, String> {
    let text = raw.trim_matches(is_js_whitespace);
    let bad = || format!("--since takes a time like 2026-12-09T08:00:00+07:00 or an age like 30m, 2h, 1d (got \"{raw}\").");
    if let Some(unit) = text.chars().last().filter(|c| matches!(c, 's' | 'm' | 'h' | 'd')) {
        let digits = &text[..text.len() - 1];
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            let n: i64 = digits.parse().map_err(|_| bad())?;
            let per = match unit {
                's' => 1_000,
                'm' => 60_000,
                'h' => 3_600_000,
                _ => 86_400_000,
            };
            return n.checked_mul(per).map(|ms| now - ms).ok_or_else(bad);
        }
    }
    DateTime::parse_from_rfc3339(text).map(|t| t.timestamp_millis()).map_err(|_| bad())
}

/// Lines read as records (`logs::index::ppm_record_start`): a record is kept or dropped whole, with its continuation lines.
/// A record waits until the next one starts, or until `end`, so `grep` can see all of it.
/// How a line that starts a record reads (time, level, area), `None` for a continuation line.
type RecordStart = fn(&str) -> Option<(f64, u8, u8)>;

pub(crate) struct RecordFilter {
    start: RecordStart,
    /// The area text before a file's first record is counted in.
    orphan_src: u8,
    /// Records kept so far, and the time of the last one kept: `kept_records` tells a new record from a continuation by it.
    kept: u64,
    kept_ts: f64,
    min_lv: u8,
    source: Option<u8>,
    since: Option<i64>,
    grep: Option<String>,
    /// The time of the record before, which a stderr line takes.
    last_ts: f64,
    pending: Vec<String>,
    pending_head: Option<(f64, u8, u8)>,
    /// What became of the last record decided: a continuation line that arrives after it follows it.
    keep: bool,
}

impl RecordFilter {
    pub(crate) fn new(opts: &LogsOptions) -> Self {
        Self::reading(opts, crate::logs::index::ppm_record_start, 2)
    }

    fn reading(opts: &LogsOptions, start: RecordStart, orphan_src: u8) -> Self {
        let min_lv = opts.level.and_then(|l| crate::logs::index::LEVELS.iter().position(|x| *x == l)).unwrap_or(0) as u8;
        Self {
            start,
            orphan_src,
            kept: 0,
            kept_ts: f64::NAN,
            min_lv,
            source: opts.source,
            since: opts.since,
            grep: opts.grep.as_ref().map(|g| g.to_lowercase()),
            last_ts: f64::NAN,
            pending: Vec::new(),
            pending_head: None,
            keep: false,
        }
    }

    pub(crate) fn push(&mut self, line: &str, out: &mut Vec<String>) {
        let start = (self.start)(line).or_else(|| {
            // Text before the first record is a record of its own with no time, as the Logs window keeps it.
            (self.pending_head.is_none() && self.last_ts.is_nan() && !self.keep && !line.is_empty()).then_some((f64::NAN, 1, self.orphan_src))
        });
        match start {
            Some((ts, lv, src)) => {
                self.end(out);
                let ts = if ts.is_nan() { self.last_ts } else { ts };
                if !ts.is_nan() {
                    self.last_ts = ts;
                }
                self.pending_head = Some((ts, lv, src));
                self.pending.push(line.to_owned());
            }
            None if self.pending_head.is_some() => self.pending.push(line.to_owned()),
            None => {
                if self.keep {
                    out.push(line.to_owned());
                }
            }
        }
    }

    /// Decides the record still waiting.
    pub(crate) fn end(&mut self, out: &mut Vec<String>) {
        let Some((ts, lv, src)) = self.pending_head.take() else { return };
        let lines = std::mem::take(&mut self.pending);
        self.keep = lv >= self.min_lv
            && self.source.is_none_or(|s| s == src)
            && self.since.is_none_or(|since| !ts.is_nan() && ts >= since as f64)
            && self.grep.as_ref().is_none_or(|g| lines.iter().any(|l| l.to_lowercase().contains(g.as_str())));
        if self.keep {
            self.kept += 1;
            self.kept_ts = ts;
            out.extend(lines);
        }
    }
}

/// The records of one log `filter` keeps, each with its time (a record with none sorts first).
fn kept_records(text: &str, mut filter: RecordFilter) -> Vec<(f64, Vec<String>)> {
    let mut records: Vec<(f64, Vec<String>)> = Vec::new();
    let take = |filter: &RecordFilter, before: u64, out: Vec<String>, records: &mut Vec<(f64, Vec<String>)>| {
        if out.is_empty() {
            return;
        }
        match records.last_mut() {
            Some(last) if filter.kept == before => last.1.extend(out),
            _ => records.push((if filter.kept_ts.is_nan() { f64::NEG_INFINITY } else { filter.kept_ts }, out)),
        }
    };
    // The file's last newline ends its last line; it does not start an empty one for `--tail` to count.
    for line in text.strip_suffix('\n').unwrap_or(text).split('\n') {
        let (before, mut out) = (filter.kept, Vec::new());
        filter.push(line, &mut out);
        take(&filter, before, out, &mut records);
    }
    let (before, mut out) = (filter.kept, Vec::new());
    filter.end(&mut out);
    take(&filter, before, out, &mut records);
    records
}

/// Separate logs as one list by time. No log's own order changes; at the same time the earlier log comes first.
fn merge_by_time(logs: Vec<Vec<(f64, Vec<String>)>>) -> Vec<String> {
    let mut heads = vec![0usize; logs.len()];
    let mut out = Vec::new();
    loop {
        let mut best: Option<usize> = None;
        for (k, log) in logs.iter().enumerate() {
            let Some(rec) = log.get(heads[k]) else { continue };
            if best.is_none_or(|b| rec.0 < logs[b][heads[b]].0) {
                best = Some(k);
            }
        }
        let Some(k) = best else { return out };
        out.extend(logs[k][heads[k]].1.iter().cloned());
        heads[k] += 1;
    }
}

/// What `ppm logs` prints from `content` (without `--follow`): the lines the options keep, the last `tail` of them, secrets
/// masked (ppm-rs's own: the reference prints the file as it is).
pub(crate) fn render_logs(content: &str, opts: &LogsOptions) -> String {
    render_logs_with(content, &[], opts)
}

/// `render_logs` with cloudflared's logs (`cloudflared.log`, `cloudflared-share.log`) read beside `ppm.log` when records are
/// read and the area asked for is `tunnel` or every area, as the Logs window reads them (ppm-rs's own).
pub(crate) fn render_logs_with(content: &str, cloudflared: &[&str], opts: &LogsOptions) -> String {
    let all_lines: Vec<&str> = content.split('\n').collect();
    let owned: Vec<String>;
    let shown: Vec<&str> = if opts.reads_records() {
        let tunnel = crate::logs::index::SOURCES.iter().position(|s| *s == "tunnel").map(|i| i as u8);
        let mut logs = vec![kept_records(content, RecordFilter::new(opts))];
        if opts.source.is_none() || opts.source == tunnel {
            for text in cloudflared {
                logs.push(kept_records(text, RecordFilter::reading(opts, crate::logs::index::cloudflared_record_start, tunnel.unwrap_or(6))));
            }
        }
        owned = if logs.len() == 1 { logs.pop().unwrap().into_iter().flat_map(|r| r.1).collect() } else { merge_by_time(logs) };
        owned.iter().map(String::as_str).collect()
    } else {
        match opts.level {
            Some(lvl) => filter_log_lines(&all_lines, lvl),
            None => all_lines,
        }
    };
    crate::logs::redact::redact_secrets_only(&tail_slice(&shown, &opts.tail).join("\n"))
}

/// Matches JS `parseInt(raw, 10)` for signed decimal integers (`+2`, `-2`, `50`, etc.).
pub(crate) fn parse_js_int(raw: &str) -> Option<i64> {
    let trimmed = raw.trim_start_matches(is_js_whitespace);
    let (neg, rest) = if let Some(r) = trimmed.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix('+') {
        (false, r)
    } else {
        (false, trimmed)
    };
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    let abs = digits.parse::<u64>().unwrap_or(u64::MAX);
    let signed = if neg {
        -(abs.min(i64::MAX as u64) as i64)
    } else {
        abs.min(i64::MAX as u64) as i64
    };
    Some(signed)
}

/// Exact JS `lines.slice(-parseInt(tailRaw, 10))` semantics.
pub(crate) fn tail_slice<'a, 'b>(lines: &'b [&'a str], tail_raw: &str) -> &'b [&'a str] {
    let len = lines.len();
    let Some(n) = parse_js_int(tail_raw) else {
        return lines;
    };
    if n == 0 {
        return lines;
    }
    let start_signed = n.saturating_neg();
    let start = if start_signed < 0 {
        len.saturating_sub(start_signed.unsigned_abs() as usize)
    } else {
        (start_signed as usize).min(len)
    };
    &lines[start..]
}

fn format_utc_ymd_hms(ts_ms: Option<i64>) -> String {
    let Some(ms) = ts_ms.filter(|&v| v > 0) else {
        return "never".to_owned();
    };
    DateTime::<Utc>::from_timestamp_millis(ms)
        .map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| "never".to_owned())
}

/// Matches `b22b8718:src/shared/logs-model.ts:rawLogLine`.
pub(crate) fn raw_log_line(entry: &Value) -> String {
    let ts_ms = entry["ts"].as_f64().map(|f| f as i64).unwrap_or(0);
    let iso = DateTime::<Utc>::from_timestamp_millis(ts_ms)
        .map(|d| d.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
        .unwrap_or_else(|| "1970-01-01T00:00:00.000Z".to_owned());
    let src = entry["src"].as_str().unwrap_or("");
    let tag = entry["tag"].as_str().unwrap_or("");
    let lv = entry["lv"].as_str().unwrap_or("info");
    let msg = entry["msg"].as_str().unwrap_or("");
    let head = if src == "tunnel" && tag == "cloudflared" {
        let cf_lvl = match lv {
            "debug" => "DBG",
            "info" => "INF",
            "warn" => "WRN",
            "error" => "ERR",
            "fatal" => "FTL",
            _ => "INF",
        };
        format!("{}Z {cf_lvl} {msg}", &iso[..19])
    } else {
        format!("[{iso}] [{}] [{tag}] {msg}", lv.to_ascii_uppercase())
    };
    let more: Vec<&str> = entry["more"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if more.is_empty() {
        head
    } else {
        format!("{head}\n{}", more.join("\n"))
    }
}

/// Builds report snippets from issue IDs (`b22b8718:src/cli/commands/logs-issues-cmd.ts:issueSnippets`).
pub(crate) fn build_issue_snippets(issues: &[Value], ids: &[String]) -> Result<Vec<Value>, String> {
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let Some(issue) = issues.iter().find(|i| i["id"].as_str() == Some(id.as_str())) else {
            return Err(format!(
                "No issue {id}; `ppm logs issues --dismissed` lists them"
            ));
        };
        let area = issue["area"].as_str().unwrap_or("");
        let title = issue["title"].as_str().unwrap_or("");
        let lines: Vec<String> = issue["lines"]
            .as_array()
            .into_iter()
            .flatten()
            .map(raw_log_line)
            .collect();
        out.push(json!({
            "label": format!("{area}: {title}"),
            "lines": lines,
        }));
    }
    Ok(out)
}

fn print_table(headers: &[&str], rows: &[Vec<String>]) {
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if let Some(w) = widths.get_mut(i) {
                *w = (*w).max(cell.chars().count());
            }
        }
    }
    let sep = format!(
        "+{}+",
        widths
            .iter()
            .map(|w| "-".repeat(w + 2))
            .collect::<Vec<_>>()
            .join("+")
    );
    let fmt_row = |cells: &[String]| {
        format!(
            "|{}|",
            cells
                .iter()
                .enumerate()
                .map(|(i, c)| format!(" {:width$} ", c, width = widths[i]))
                .collect::<Vec<_>>()
                .join("|")
        )
    };
    let header_cells: Vec<String> = headers.iter().map(|s| (*s).to_owned()).collect();
    println!("{sep}");
    println!("{}", fmt_row(&header_cells));
    println!("{sep}");
    for row in rows {
        println!("{}", fmt_row(row));
    }
    println!("{sep}");
}

fn print_issues(result: &Value, show_dismissed: bool) {
    let all_issues = result["issues"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let shown: Vec<&Value> = all_issues
        .iter()
        .filter(|i| show_dismissed || !i["dismissed"].as_bool().unwrap_or(false))
        .collect();
    if shown.is_empty() {
        if show_dismissed {
            println!("No issues.");
        } else {
            println!("No issues (dismissed ones are hidden; --dismissed shows them).");
        }
    } else {
        let rows: Vec<Vec<String>> = shown
            .iter()
            .map(|i| {
                let id = i["id"].as_str().unwrap_or("").to_owned();
                let cls = i["cls"].as_str().unwrap_or("");
                let kind = if i["dismissed"].as_bool().unwrap_or(false) {
                    format!("{cls} (dismissed)")
                } else {
                    cls.to_owned()
                };
                let area = i["area"].as_str().unwrap_or("").to_owned();
                let title = i["title"].as_str().unwrap_or("").to_owned();
                let count = i["count"]
                    .as_f64()
                    .map(|f| (f as i64).to_string())
                    .unwrap_or_else(|| "0".into());
                let last = format_utc_ymd_hms(i["last"].as_f64().map(|f| f as i64));
                vec![id, kind, area, title, count, last]
            })
            .collect();
        print_table(&["ID", "Kind", "Area", "Title", "Count", "Last"], &rows);
    }

    let analyzed_at = format_utc_ymd_hms(result["analyzedAt"].as_f64().map(|f| f as i64));
    let model = result["model"].as_str().unwrap_or("");
    let unsorted = result["unsorted"].as_f64().map(|f| f as i64).unwrap_or(0);
    let auto_str = if result["auto"].as_bool().unwrap_or(false) {
        "on"
    } else {
        "off"
    };
    let running_suffix = if result["running"].as_bool().unwrap_or(false) {
        " · sorting now"
    } else {
        ""
    };
    println!(
        "Sorted {analyzed_at} by {model} · {unsorted} unsorted · auto {auto_str}{running_suffix}"
    );
    if let Some(err) = result["error"].as_str().filter(|s| !s.is_empty()) {
        println!("! The last sort failed: {err}");
    }
}

async fn logs_api(
    client: &mut CliClient,
    method: &str,
    sub: &str,
    body: Option<Value>,
    timeout: Duration,
) -> Result<Value, String> {
    match client
        .request(method, &format!("/logs{sub}"), body, timeout)
        .await
    {
        Ok(v) => Ok(v),
        Err(ClientError::ServerDown(_)) => Err(
            "The Logs window's issues live in the running PPM. Start PPM (`ppm start`) and run this again."
                .into(),
        ),
        Err(other) => Err(other.to_string()),
    }
}

fn print_logs_help() {
    print!("{}", super::family_help::logs());
}

fn print_issues_help() {
    println!(
        "Usage: ppm logs issues [options] [command]\n\n\
         The errors and warnings of the last 24 hours, sorted into issues by AI (as the Logs window shows them)\n\n\
         Options:\n\
         \x20 --dismissed          Include dismissed issues\n\
         \x20 --json               Print JSON\n\
         \x20 -h, --help           display help for command\n\n\
         Commands:\n\
         \x20 analyze [options]    Sort the errors and warnings no issue covers yet, and wait for the result\n\
         \x20 auto <state>         Turn automatic sorting on or off\n\
         \x20 dismiss <id>         Hide an issue; a later sort keeps it hidden\n\
         \x20 undismiss [options] [id]  Bring a dismissed issue back, or every one with --all"
    );
}

fn print_report_help() {
    println!(
        "Usage: ppm logs report [options] [command]\n\n\
         Draft a bug report from issues\n\n\
         Options:\n\
         \x20 -h, --help                         display help for command\n\n\
         Commands:\n\
         \x20 draft [options] <ids...>           Draft a GitHub bug report from issues' lines with AI"
    );
}

pub(crate) async fn cmd_logs(ctx: CliContext, args: &[String]) {
    if let Some(first) = args.first().map(String::as_str) {
        match first {
            "issues" => {
                cmd_logs_issues(ctx, &args[1..]).await;
                return;
            }
            "report" => {
                cmd_logs_report(ctx, &args[1..]).await;
                return;
            }
            "help" => {
                print_logs_help();
                return;
            }
            _ => {}
        }
    }

    if is_help_flag(args) {
        print_logs_help();
        return;
    }

    let mut tail_raw: Option<String> = None;
    let mut follow = false;
    let mut clear = false;
    let mut level_raw: Option<String> = None;
    let mut source_raw: Option<String> = None;
    let mut since_raw: Option<String> = None;
    let mut grep: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let tok = args[i].as_str();
        match tok {
            "-f" | "--follow" => follow = true,
            "--clear" => clear = true,
            "-n" | "--tail" => {
                let Some(val) = args.get(i + 1) else {
                    fail(&format!("option '{tok}' argument missing"));
                };
                tail_raw = Some(val.clone());
                i += 1;
            }
            "-l" | "--level" => {
                let Some(val) = args.get(i + 1) else {
                    fail(&format!("option '{tok}' argument missing"));
                };
                level_raw = Some(val.clone());
                i += 1;
            }
            "--source" | "--since" | "--grep" => {
                let Some(val) = args.get(i + 1) else {
                    fail(&format!("option '{tok} <{}>' argument missing", if tok == "--grep" { "text" } else { &tok[2..] }));
                };
                match tok {
                    "--source" => source_raw = Some(val.clone()),
                    "--since" => since_raw = Some(val.clone()),
                    _ => grep = Some(val.clone()),
                }
                i += 1;
            }
            other if other.starts_with("--source=") => source_raw = Some(other["--source=".len()..].to_owned()),
            other if other.starts_with("--since=") => since_raw = Some(other["--since=".len()..].to_owned()),
            other if other.starts_with("--grep=") => grep = Some(other["--grep=".len()..].to_owned()),
            other if other.starts_with("--tail=") => {
                tail_raw = Some(other["--tail=".len()..].to_owned());
            }
            other if other.starts_with("--level=") => {
                level_raw = Some(other["--level=".len()..].to_owned());
            }
            other if other.starts_with('-') => {
                fail(&format!("unknown option '{other}'"));
            }
            other => {
                eprintln!("error: unknown command '{other}'");
                std::process::exit(1);
            }
        }
        i += 1;
    }

    print_banner();
    let log_file: PathBuf = ctx.home.join("ppm.log");

    if clear {
        if let Some(parent) = log_file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Err(e) = fs::write(&log_file, "") {
            fail(&format!("Failed to clear {}: {e}", log_file.display()));
        }
        println!("Logs cleared.");
        return;
    }

    if !log_file.exists() {
        println!("No log file found. Start PPM daemon first.");
        return;
    }

    let min_level = match level_raw.as_deref() {
        None => None,
        Some(raw) => match parse_log_level(raw) {
            Some(lvl) => Some(lvl),
            None => {
                eprintln!(
                    "Unknown level \"{raw}\". Use one of: {}.",
                    LOG_LEVELS.join(", ")
                );
                std::process::exit(1);
            }
        },
    };

    let source = match source_raw.as_deref().map(parse_source) {
        None => None,
        Some(Ok(source)) => source,
        Some(Err(e)) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    let since = match since_raw.as_deref().map(|raw| parse_since(raw, Utc::now().timestamp_millis())) {
        None => None,
        Some(Ok(ms)) => Some(ms),
        Some(Err(e)) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    let opts = LogsOptions { level: min_level, source, since, grep, tail: tail_raw.unwrap_or_else(|| "50".into()) };

    let raw_bytes = match fs::read(&log_file) {
        Ok(b) => b,
        Err(e) => fail(&format!("Failed to read {}: {e}", log_file.display())),
    };
    let content = String::from_utf8_lossy(&raw_bytes);
    // Records from cloudflared's logs too, as the Logs window shows them; `--follow` then reads `ppm.log` alone.
    let cloudflared: Vec<String> = if opts.reads_records() {
        [crate::logs::store::cloudflared_log_path(&ctx.home), crate::logs::store::share_connector_log_path(&ctx.home)]
            .iter()
            .filter_map(|p| fs::read(p).ok())
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .collect()
    } else {
        Vec::new()
    };
    let cloudflared: Vec<&str> = cloudflared.iter().map(String::as_str).collect();
    let last_n = render_logs_with(&content, &cloudflared, &opts);
    if last_n.trim_matches(is_js_whitespace).is_empty() {
        if !opts.reads_records() {
            // The reference stops here, `--follow` or not.
            println!("Log file is empty.");
            return;
        }
        // Nothing matches yet; `--follow` still waits for a record that does.
        println!("No log lines match.");
    } else {
        println!("{last_n}");
    }

    if follow {
        follow_log_file(&log_file, &opts).await;
    }
}

async fn follow_stop_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate()).ok();
        let mut int = signal(SignalKind::interrupt()).ok();
        tokio::select! {
            _ = async {
                if let Some(s) = term.as_mut() { s.recv().await; } else { std::future::pending::<()>().await; }
            } => {}
            _ = async {
                if let Some(s) = int.as_mut() { s.recv().await; } else { std::future::pending::<()>().await; }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn follow_log_file(log_file: &PathBuf, opts: &LogsOptions) {
    let mut last_size = fs::metadata(log_file).map(|m| m.len()).unwrap_or(0);
    println!("\n--- Following logs (Ctrl+C to stop) ---\n");
    let _ = io::stdout().flush();

    let mut filter = (!opts.reads_records()).then(|| opts.level.map(LogLineFilter::new)).flatten();
    let mut records = opts.reads_records().then(|| RecordFilter::new(opts));
    let mut partial = String::new();

    loop {
        tokio::select! {
            _ = follow_stop_signal() => break,
            _ = tokio::time::sleep(Duration::from_millis(100)) => {
                let Ok(meta) = fs::metadata(log_file) else {
                    continue;
                };
                let new_size = meta.len();
                // Match pinned TS `logs.ts`: keep `last_size` across truncation/clear and only
                // emit once the file grows beyond its prior length.
                if new_size <= last_size {
                    // Quiet for a poll: the record still waiting is whole.
                    if let Some(records) = records.as_mut() {
                        let mut out = Vec::new();
                        records.end(&mut out);
                        write_redacted_lines(&out, &mut io::stdout());
                    }
                }
                if new_size > last_size {
                    if let Ok(mut f) = File::open(log_file) {
                        if f.seek(SeekFrom::Start(last_size)).is_ok() {
                            let to_read = (new_size - last_size) as usize;
                            let mut buf = vec![0u8; to_read];
                            if let Ok(n) = f.read(&mut buf) {
                                last_size += n as u64;
                                let text = String::from_utf8_lossy(&buf[..n]);
                                match records.as_mut() {
                                    Some(records) => emit_follow_records(&text, &mut partial, records, &mut io::stdout()),
                                    None => emit_follow_chunk(&text, &mut partial, filter.as_mut(), &mut io::stdout()),
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

pub(crate) fn emit_follow_chunk<W: Write>(
    chunk: &str,
    partial: &mut String,
    filter: Option<&mut LogLineFilter>,
    writer: &mut W,
) {
    match filter {
        None => {
            // Whole lines only, so a secret cut across two reads is masked once it is whole (ppm-rs's own masking).
            partial.push_str(chunk);
            if let Some(last_nl) = partial.rfind('\n') {
                let complete = partial[..=last_nl].to_owned();
                *partial = partial[last_nl + 1..].to_owned();
                let _ = writer.write_all(crate::logs::redact::redact_secrets_only(&complete).as_bytes());
                let _ = writer.flush();
            }
        }
        Some(f) => {
            partial.push_str(chunk);
            if let Some(last_nl) = partial.rfind('\n') {
                let complete = partial[..last_nl].to_owned();
                let remainder = partial[last_nl + 1..].to_owned();
                *partial = remainder;
                let kept: Vec<&str> = complete.split('\n').filter(|l| f.accepts(l)).collect();
                if !kept.is_empty() {
                    let _ = writeln!(writer, "{}", crate::logs::redact::redact_secrets_only(&kept.join("\n")));
                    let _ = writer.flush();
                }
            }
        }
    }
}

/// `--follow` with `--source`, `--since` or `--grep`: whole lines go through the record filter; the record still waiting is
/// decided when the next one starts, or when the file has been quiet for a poll (`RecordFilter::end`).
pub(crate) fn emit_follow_records<W: Write>(chunk: &str, partial: &mut String, filter: &mut RecordFilter, writer: &mut W) {
    partial.push_str(chunk);
    let Some(last_nl) = partial.rfind('\n') else { return };
    let complete = partial[..last_nl].to_owned();
    *partial = partial[last_nl + 1..].to_owned();
    let mut out = Vec::new();
    for line in complete.split('\n') {
        filter.push(line, &mut out);
    }
    write_redacted_lines(&out, writer);
}

fn write_redacted_lines<W: Write>(lines: &[String], writer: &mut W) {
    if !lines.is_empty() {
        let _ = writeln!(writer, "{}", crate::logs::redact::redact_secrets_only(&lines.join("\n")));
        let _ = writer.flush();
    }
}

async fn cmd_logs_issues(ctx: CliContext, args: &[String]) {
    if let Some(sub) = args.first().map(String::as_str) {
        match sub {
            "help" => {
                print_issues_help();
                return;
            }
            "analyze" => {
                let rest = &args[1..];
                if is_help_flag(rest) {
                    println!(
                        "Usage: ppm logs issues analyze [options]\n\n\
                         Sort the errors and warnings no issue covers yet, and wait for the result\n\n\
                         Options:\n\
                         \x20 --full      Sort every pattern in the window again from scratch\n\
                         \x20 -h, --help  display help for command"
                    );
                    return;
                }
                let mut full = false;
                for tok in rest {
                    match tok.as_str() {
                        "--full" => full = true,
                        other => fail(&format!("unknown option '{other}'")),
                    }
                }
                print_banner();
                let mut client = CliClient::new(ctx);
                if let Err(e) = logs_api(
                    &mut client,
                    "POST",
                    "/issues/analyze",
                    Some(json!({ "full": full })),
                    DEFAULT_TIMEOUT,
                )
                .await
                {
                    fail(&e);
                }
                println!("Sorting...");
                let deadline = Instant::now() + ANALYZE_WAIT;
                while Instant::now() < deadline {
                    let summary =
                        match logs_api(&mut client, "GET", "/issues/summary", None, DEFAULT_TIMEOUT)
                            .await
                        {
                            Ok(s) => s,
                            Err(e) => fail(&e),
                        };
                    if summary["running"] != true {
                        match logs_api(&mut client, "GET", "/issues", None, DEFAULT_TIMEOUT).await {
                            Ok(res) => {
                                print_issues(&res, false);
                                return;
                            }
                            Err(e) => fail(&e),
                        }
                    }
                    tokio::time::sleep(POLL_INTERVAL).await;
                }
                fail("The sort is still running; check later with `ppm logs issues`.");
            }
            "auto" => {
                let rest = &args[1..];
                if is_help_flag(rest) {
                    println!(
                        "Usage: ppm logs issues auto <state>\n\n\
                         Turn automatic sorting on or off\n\n\
                         Options:\n\
                         \x20 -h, --help  display help for command"
                    );
                    return;
                }
                let Some(state) = rest.first().map(String::as_str) else {
                    fail("missing required argument 'state'");
                };
                if rest.len() > 1 {
                    fail(&format!("too many arguments: '{}'", rest[1]));
                }
                print_banner();
                if state != "on" && state != "off" {
                    fail("Use on or off");
                }
                let mut client = CliClient::new(ctx);
                if let Err(e) = logs_api(
                    &mut client,
                    "POST",
                    "/issues/auto",
                    Some(json!({ "on": state == "on" })),
                    DEFAULT_TIMEOUT,
                )
                .await
                {
                    fail(&e);
                }
                println!("✓ Automatic sorting {state}");
                return;
            }
            "dismiss" => {
                let rest = &args[1..];
                if is_help_flag(rest) {
                    println!(
                        "Usage: ppm logs issues dismiss <id>\n\n\
                         Hide an issue; a later sort keeps it hidden\n\n\
                         Options:\n\
                         \x20 -h, --help  display help for command"
                    );
                    return;
                }
                let Some(id) = rest.first() else {
                    fail("missing required argument 'id'");
                };
                if rest.len() > 1 {
                    fail(&format!("too many arguments: '{}'", rest[1]));
                }
                print_banner();
                let mut client = CliClient::new(ctx);
                let path = format!("/issues/{}/dismiss", utf8_percent_encode(id, ENCODE_URI_COMPONENT));
                if let Err(e) = logs_api(&mut client, "POST", &path, None, DEFAULT_TIMEOUT).await {
                    fail(&e);
                }
                println!("✓ Issue {id} dismissed");
                return;
            }
            "undismiss" => {
                let rest = &args[1..];
                if is_help_flag(rest) {
                    println!(
                        "Usage: ppm logs issues undismiss [options] [id]\n\n\
                         Bring a dismissed issue back, or every one with --all\n\n\
                         Options:\n\
                         \x20 --all       Bring back every dismissed issue\n\
                         \x20 -h, --help  display help for command"
                    );
                    return;
                }
                let mut all = false;
                let mut id_opt: Option<String> = None;
                for tok in rest {
                    match tok.as_str() {
                        "--all" => all = true,
                        other if other.starts_with('-') => fail(&format!("unknown option '{other}'")),
                        _ => {
                            if id_opt.is_some() {
                                fail(&format!("too many arguments: '{tok}'"));
                            }
                            id_opt = Some(tok.clone());
                        }
                    }
                }
                print_banner();
                if id_opt.is_some() == all {
                    fail("Name one issue, or pass --all");
                }
                let mut client = CliClient::new(ctx);
                if all {
                    if let Err(e) =
                        logs_api(&mut client, "POST", "/issues/undismiss-all", None, DEFAULT_TIMEOUT)
                            .await
                    {
                        fail(&e);
                    }
                    println!("✓ Every dismissed issue is back");
                } else {
                    let id = id_opt.unwrap();
                    let path = format!(
                        "/issues/{}/undismiss",
                        utf8_percent_encode(&id, ENCODE_URI_COMPONENT)
                    );
                    if let Err(e) = logs_api(&mut client, "POST", &path, None, DEFAULT_TIMEOUT).await
                    {
                        fail(&e);
                    }
                    println!("✓ Issue {id} is back");
                }
                return;
            }
            _ => {}
        }
    }

    if is_help_flag(args) {
        print_issues_help();
        return;
    }

    let mut dismissed = false;
    let mut json_mode = false;
    for tok in args {
        match tok.as_str() {
            "--dismissed" => dismissed = true,
            "--json" => json_mode = true,
            other if other.starts_with('-') => fail(&format!("unknown option '{other}'")),
            other => {
                eprintln!("error: unknown command '{other}'");
                std::process::exit(1);
            }
        }
    }
    if !json_mode {
        print_banner();
    }
    let mut client = CliClient::new(ctx);
    let result = match logs_api(&mut client, "GET", "/issues", None, DEFAULT_TIMEOUT).await {
        Ok(r) => r,
        Err(e) => fail(&e),
    };
    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(&result).unwrap_or_else(|_| "{}".into())
        );
        return;
    }
    print_issues(&result, dismissed);
}

async fn cmd_logs_report(ctx: CliContext, args: &[String]) {
    let Some(sub) = args.first().map(String::as_str) else {
        print_report_help();
        return;
    };
    let rest = &args[1..];
    match sub {
        "-h" | "--help" | "help" => {
            print_report_help();
        }
        "draft" => {
            if is_help_flag(rest) {
                println!(
                    "Usage: ppm logs report draft [options] <ids...>\n\n\
                     Draft a GitHub bug report from issues' lines with AI, and print it (nothing is posted)\n\n\
                     Options:\n\
                     \x20 --note <text>  What you saw, for the draft to use\n\
                     \x20 --json         Print JSON\n\
                     \x20 -h, --help     display help for command"
                );
                return;
            }
            let mut note: Option<String> = None;
            let mut json_mode = false;
            let mut ids: Vec<String> = Vec::new();
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--json" => {
                        json_mode = true;
                        i += 1;
                    }
                    "--note" => {
                        let Some(val) = rest.get(i + 1) else {
                            fail("option '--note' argument missing");
                        };
                        note = Some(val.clone());
                        i += 2;
                    }
                    other if other.starts_with("--note=") => {
                        note = Some(other["--note=".len()..].to_owned());
                        i += 1;
                    }
                    other if other.starts_with('-') => {
                        fail(&format!("unknown option '{other}'"));
                    }
                    _ => {
                        ids.push(rest[i].clone());
                        i += 1;
                    }
                }
            }
            if ids.is_empty() {
                fail("missing required argument 'ids'");
            }
            if !json_mode {
                print_banner();
            }
            let mut client = CliClient::new(ctx);
            let known_res = match logs_api(&mut client, "GET", "/issues", None, DEFAULT_TIMEOUT).await
            {
                Ok(r) => r,
                Err(e) => fail(&e),
            };
            let known = known_res["issues"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let snippets = match build_issue_snippets(known, &ids) {
                Ok(s) => s,
                Err(e) => fail(&e),
            };
            let environment =
                match logs_api(&mut client, "GET", "/environment", None, DEFAULT_TIMEOUT).await {
                    Ok(env) => env,
                    Err(e) => fail(&e),
                };
            let mut body = json!({
                "snippets": snippets,
                "environment": environment,
            });
            if let Some(n) = note.filter(|s| !s.is_empty()) {
                body["note"] = json!(n);
            }
            let draft = match logs_api(
                &mut client,
                "POST",
                "/report/draft",
                Some(body),
                DRAFT_TIMEOUT,
            )
            .await
            {
                Ok(d) => d,
                Err(e) => fail(&e),
            };
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&draft).unwrap_or_else(|_| "{}".into())
                );
                return;
            }
            let title = draft["title"].as_str().unwrap_or("");
            let labels: Vec<&str> = draft["labels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let labels_str = if labels.is_empty() {
                "—".to_owned()
            } else {
                labels.join(", ")
            };
            let what = draft["what"].as_str().unwrap_or("");
            let steps = draft["steps"].as_str().unwrap_or("");
            let expected = draft["expected"].as_str().unwrap_or("");
            let model = draft["model"].as_str().unwrap_or("");
            println!(
                "Title: {title}\nLabels: {labels_str}\n\nWhat happened:\n{what}\n\nSteps:\n{steps}\n\nExpected:\n{expected}"
            );
            println!(
                "Drafted by {model}. Nothing was posted; open the report yourself at https://github.com/{LOGS_ISSUE_REPO}/issues/new"
            );
        }
        other => {
            eprintln!("error: unknown command '{other}'");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_log_level_normalizes_and_rejects_unknown() {
        assert_eq!(parse_log_level(" WARN "), Some("warn"));
        assert_eq!(parse_log_level("debug"), Some("debug"));
        assert_eq!(parse_log_level("FATAL"), Some("fatal"));
        assert_eq!(parse_log_level("trace"), None);
    }

    #[test]
    fn filter_log_lines_drops_leading_orphan_and_preserves_multiline_continuations() {
        let lines = vec![
            "orphan continuation before first record",
            "[2026-12-03T10:00:00.000Z] [DEBUG] [chat] noisy debug",
            "  debug stack frame",
            "[2026-12-03T10:00:01.000Z] [WARN] [server] slow query",
            "  at query.rs:42",
            "[2026-12-03T10:00:02.000Z] [INFO] [server] ok",
            "[2026-12-03T10:00:03.000Z] [ERROR] [tunnel] disconnect",
        ];
        let filtered = filter_log_lines(&lines, "warn");
        assert_eq!(
            filtered,
            vec![
                "[2026-12-03T10:00:01.000Z] [WARN] [server] slow query",
                "  at query.rs:42",
                "[2026-12-03T10:00:03.000Z] [ERROR] [tunnel] disconnect",
            ]
        );
    }

    #[test]
    fn following_without_a_filter_masks_a_secret_cut_across_two_reads() {
        let mut partial = String::new();
        let mut out = Vec::<u8>::new();
        emit_follow_chunk("[2026-12-03T10:00:00.000Z] [WARN] [proxy] password=hun", &mut partial, None, &mut out);
        assert!(out.is_empty(), "a line is written once it is whole");
        emit_follow_chunk("ter2 retry\nnext", &mut partial, None, &mut out);
        let text = String::from_utf8(out).unwrap();
        assert!(!text.contains("hunter2") && text.ends_with("retry\n") && !text.contains("next"), "{text}");
    }

    #[test]
    fn follow_chunk_carries_partial_lines_and_continuation_state() {
        let mut partial = String::new();
        let mut filter = LogLineFilter::new("error");
        let mut out = Vec::<u8>::new();

        // Split an ERROR record across two chunks plus a continuation line.
        emit_follow_chunk(
            "[2026-12-03T10:00:00.000Z] [INFO] [srv] ignored\n[2026-12-03T10:00:01.000Z] [ERR",
            &mut partial,
            Some(&mut filter),
            &mut out,
        );
        assert!(out.is_empty());
        emit_follow_chunk(
            "OR] [srv] boom\n  trace line 1\n[2026-12-03T10:00:02.000Z] [DEBUG] [srv] skip\n",
            &mut partial,
            Some(&mut filter),
            &mut out,
        );
        let text = String::from_utf8(out).unwrap();
        assert_eq!(
            text,
            "[2026-12-03T10:00:01.000Z] [ERROR] [srv] boom\n  trace line 1\n"
        );
    }

    #[test]
    fn raw_log_line_and_issue_snippets_match_reference_format() {
        let srv_entry = json!({
            "ts": 1764756000000.0,
            "src": "server",
            "lv": "error",
            "tag": "chat",
            "msg": "boom",
            "more": ["  stack 1", "  stack 2"]
        });
        assert_eq!(
            raw_log_line(&srv_entry),
            "[2025-12-03T10:00:00.000Z] [ERROR] [chat] boom\n  stack 1\n  stack 2"
        );

        let cf_entry = json!({
            "ts": 1764756000000.0,
            "src": "tunnel",
            "lv": "warn",
            "tag": "cloudflared",
            "msg": "reconnecting"
        });
        assert_eq!(
            raw_log_line(&cf_entry),
            "2025-12-03T10:00:00Z WRN reconnecting"
        );

        let issues = vec![json!({
            "id": "iss-1",
            "area": "Server",
            "title": "Chat boom",
            "lines": [srv_entry]
        })];
        let snips = build_issue_snippets(&issues, &["iss-1".into()]).unwrap();
        assert_eq!(snips[0]["label"], "Server: Chat boom");
        assert_eq!(
            snips[0]["lines"][0],
            "[2025-12-03T10:00:00.000Z] [ERROR] [chat] boom\n  stack 1\n  stack 2"
        );
        assert!(build_issue_snippets(&issues, &["missing".into()])
            .unwrap_err()
            .contains("No issue missing"));
    }

    #[test]
    fn tail_slice_matches_js_signed_parse_int_and_array_slice() {
        let lines = vec!["a", "b", "c", "d", "e"];
        assert_eq!(tail_slice(&lines, "+2"), &["d", "e"]);
        assert_eq!(tail_slice(&lines, "2"), &["d", "e"]);
        assert_eq!(tail_slice(&lines, "-2"), &["c", "d", "e"]);
        assert_eq!(tail_slice(&lines, "-99"), &[] as &[&str]);
        assert_eq!(tail_slice(&lines, "0"), &["a", "b", "c", "d", "e"]);
        assert_eq!(tail_slice(&lines, "notanumber"), &["a", "b", "c", "d", "e"]);
        // ECMAScript leading whitespace: U+FEFF is trimmed (parsed as +2 -> d,e),
        // while U+0085 (NEL) is NOT ECMAScript whitespace (NaN -> all five).
        assert_eq!(tail_slice(&lines, "\u{FEFF}+2"), &["d", "e"]);
        assert_eq!(tail_slice(&lines, "\u{0085}-2"), &["a", "b", "c", "d", "e"]);
        // Empty string (`--tail=`) yields NaN -> all lines (unlike omitted `--tail` -> "50").
        let sixty_owned: Vec<String> = (1..=60).map(|i| format!("L{i:02}")).collect();
        let sixty: Vec<&str> = sixty_owned.iter().map(String::as_str).collect();
        assert_eq!(tail_slice(&sixty, "").len(), 60);
        assert_eq!(tail_slice(&sixty, "50").len(), 50);
    }

    const RECORDS: &str = "orphan text before any record\n\
        [2026-12-09T03:00:00.000Z] [INFO] [chat] hello\n\
        [2026-12-09T03:10:00.000Z] [ERROR] [scheduler] tick failed for x\n\
        \x20 at stack line\n\
        Error: boom from stderr\n\
        [2026-12-09T03:20:00.000Z] [WARN] [scheduler] slow tick\n\
        [2026-12-09T03:30:00.000Z] [INFO] [notify] sent TICK digest\n";

    fn shown(opts: LogsOptions) -> Vec<String> {
        render_logs(RECORDS, &opts).lines().map(str::to_owned).collect()
    }

    fn opts() -> LogsOptions {
        LogsOptions { level: None, source: None, since: None, grep: None, tail: "50".into() }
    }

    #[test]
    fn source_grep_and_since_pick_whole_records_with_their_continuation_lines() {
        let auto = shown(LogsOptions { source: parse_source("auto").unwrap(), ..opts() });
        assert_eq!(
            auto,
            [
                "[2026-12-09T03:10:00.000Z] [ERROR] [scheduler] tick failed for x",
                "  at stack line",
                "[2026-12-09T03:20:00.000Z] [WARN] [scheduler] slow tick",
                "[2026-12-09T03:30:00.000Z] [INFO] [notify] sent TICK digest",
            ]
        );
        // A stderr line starts a record of its own in the server's area, as the Logs window reads it.
        let server = shown(LogsOptions { source: parse_source(" Server ").unwrap(), since: Some(0), ..opts() });
        assert_eq!(server, ["Error: boom from stderr"]);
        // --grep is literal and ignores case; a match in a continuation line brings its whole record.
        let grep = shown(LogsOptions { grep: Some("TICK".into()), ..opts() });
        assert_eq!(grep.len(), 4, "{grep:?}");
        let stack = shown(LogsOptions { grep: Some("stack line".into()), ..opts() });
        assert_eq!(stack, ["[2026-12-09T03:10:00.000Z] [ERROR] [scheduler] tick failed for x", "  at stack line"]);
        assert!(shown(LogsOptions { grep: Some("t.ck".into()), ..opts() }).is_empty(), "not a regular expression");
        // --since keeps records from that time on; text with no time of its own goes with its record, and the orphan line has none.
        let since = shown(LogsOptions { since: Some(parse_since("2026-12-09T03:15:00Z", 0).unwrap()), ..opts() });
        assert_eq!(since, ["[2026-12-09T03:20:00.000Z] [WARN] [scheduler] slow tick", "[2026-12-09T03:30:00.000Z] [INFO] [notify] sent TICK digest"]);
        let warn = shown(LogsOptions { level: Some("warn"), source: parse_source("auto").unwrap(), ..opts() });
        assert_eq!(warn.len(), 3, "{warn:?}");
        let tail = shown(LogsOptions { source: parse_source("auto").unwrap(), tail: "1".into(), ..opts() });
        assert_eq!(tail, ["[2026-12-09T03:30:00.000Z] [INFO] [notify] sent TICK digest"]);
    }

    #[test]
    fn without_the_new_options_the_lines_are_the_reference_s_and_secrets_are_masked() {
        // Only --level: the reference's line filter, where a stderr line follows the record above it.
        let warn = shown(LogsOptions { level: Some("warn"), ..opts() });
        assert_eq!(warn[1..], ["  at stack line".to_string(), "Error: boom from stderr".into(), "[2026-12-09T03:20:00.000Z] [WARN] [scheduler] slow tick".into()]);
        assert_eq!(shown(opts()).len(), 7);
        let secret = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789";
        let text = format!("[2026-12-09T03:00:00.000Z] [WARN] [proxy] retry token={secret} Authorization: Bearer abc.def\n");
        let out = render_logs(&text, &opts());
        assert!(!out.contains(secret) && !out.contains("abc.def") && out.contains("[REDACTED]"), "{out}");
        let grep = render_logs(&text, &LogsOptions { grep: Some("retry".into()), ..opts() });
        assert!(!grep.contains(secret) && grep.contains("retry"), "{grep}");
    }

    #[test]
    fn source_tunnel_reads_cloudflareds_logs_beside_ppm_log_in_time_order() {
        let ppm = "[2026-12-09T03:00:00.000Z] [INFO] [tunnel] starting\n[2026-12-09T03:00:05.000Z] [INFO] [chat] hello\n";
        let cf = "2026-12-09T03:00:01Z INF Registered tunnel connection\n";
        let share = "2026-12-09T03:00:02Z ERR share connector failed password=hunter2\n  retrying\n2026-12-09T03:00:09Z INF up\n";
        let tunnel = LogsOptions { source: parse_source("tunnel").unwrap(), ..opts() };
        let out: Vec<String> = render_logs_with(ppm, &[cf, share], &tunnel).lines().map(str::to_owned).collect();
        assert_eq!(
            out,
            [
                "[2026-12-09T03:00:00.000Z] [INFO] [tunnel] starting",
                "2026-12-09T03:00:01Z INF Registered tunnel connection",
                "2026-12-09T03:00:02Z ERR share connector failed password=[REDACTED]",
                "  retrying",
                "2026-12-09T03:00:09Z INF up",
            ]
        );
        // Every area: they sit among ppm.log's records; another area: they are not read; no record option: neither.
        let grep = render_logs_with(ppm, &[cf, share], &LogsOptions { grep: Some("e".into()), ..opts() });
        assert_eq!(grep.lines().count(), 5, "{grep}");
        let ai = render_logs_with(ppm, &[cf, share], &LogsOptions { source: parse_source("ai").unwrap(), ..opts() });
        assert_eq!(ai, "[2026-12-09T03:00:05.000Z] [INFO] [chat] hello");
        assert_eq!(render_logs_with(ppm, &[cf, share], &opts()), render_logs(ppm, &opts()));
        let errors = render_logs_with(ppm, &[cf, share], &LogsOptions { level: Some("error"), source: parse_source("tunnel").unwrap(), ..opts() });
        assert_eq!(errors, "2026-12-09T03:00:02Z ERR share connector failed password=[REDACTED]\n  retrying");
    }

    #[test]
    fn since_takes_a_time_or_an_age_and_source_names_an_area_of_ppm_log() {
        let now = 1_765_250_000_000;
        assert_eq!(parse_since("30m", now), Ok(now - 30 * 60_000));
        assert_eq!(parse_since(" 2h ", now), Ok(now - 2 * 3_600_000));
        assert_eq!(parse_since("1d", now), Ok(now - 86_400_000));
        assert_eq!(parse_since("45s", now), Ok(now - 45_000));
        assert_eq!(parse_since("2026-12-09T08:00:00+07:00", now), Ok(1_796_778_000_000));
        for bad in ["", "soon", "-5m", "5w", "2026-13-01T00:00:00Z"] {
            assert!(parse_since(bad, now).unwrap_err().contains("--since"), "{bad}");
        }
        assert!(parse_source("nope").unwrap_err().contains("ai, shell, server, ext, files, auto, tunnel"));
        assert!(parse_source("browser").unwrap_err().contains("ppm_logs_search"));
        assert!(parse_source("all").is_ok());
    }

    #[test]
    fn following_with_a_filter_decides_each_record_once_it_is_whole() {
        let mut filter = RecordFilter::new(&LogsOptions { grep: Some("stack".into()), ..opts() });
        let mut partial = String::new();
        let mut out = Vec::new();
        emit_follow_records("[2026-12-09T03:10:00.000Z] [ERROR] [scheduler] tick failed\n  at sta", &mut partial, &mut filter, &mut out);
        assert!(out.is_empty(), "the stack line has not arrived whole");
        emit_follow_records("ck line\n[2026-12-09T03:11:00.000Z] [INFO] [chat] other\n", &mut partial, &mut filter, &mut out);
        assert_eq!(String::from_utf8(out).unwrap(), "[2026-12-09T03:10:00.000Z] [ERROR] [scheduler] tick failed\n  at stack line\n");
    }
}
