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
    println!(
        "Usage: ppm logs [options] [command]\n\n\
         View PPM daemon logs\n\n\
         Options:\n\
         \x20 -n, --tail <lines>   Number of lines to show (default: \"50\")\n\
         \x20 -f, --follow         Follow log output\n\
         \x20 -l, --level <level>  Only this level and above: debug, info, warn, error, fatal\n\
         \x20 --clear              Clear log file\n\
         \x20 -h, --help           display help for command\n\n\
         Commands:\n\
         \x20 issues [options]     The errors and warnings of the last 24 hours, sorted into issues by AI\n\
         \x20 report               Draft a bug report from issues\n\
         \x20 help [command]       display help for command"
    );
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

    let raw_bytes = match fs::read(&log_file) {
        Ok(b) => b,
        Err(e) => fail(&format!("Failed to read {}: {e}", log_file.display())),
    };
    let content = String::from_utf8_lossy(&raw_bytes);
    let all_lines: Vec<&str> = content.split('\n').collect();
    let shown: Vec<&str> = match min_level {
        Some(lvl) => filter_log_lines(&all_lines, lvl),
        None => all_lines,
    };
    let tail_str = tail_raw.as_deref().unwrap_or("50");
    let slice = tail_slice(&shown, tail_str);
    let last_n = slice.join("\n");
    if last_n.trim_matches(is_js_whitespace).is_empty() {
        println!("Log file is empty.");
        return;
    }
    println!("{last_n}");

    if follow {
        follow_log_file(&log_file, min_level).await;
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

async fn follow_log_file(log_file: &PathBuf, min_level: Option<&'static str>) {
    let mut last_size = fs::metadata(log_file).map(|m| m.len()).unwrap_or(0);
    println!("\n--- Following logs (Ctrl+C to stop) ---\n");
    let _ = io::stdout().flush();

    let mut filter = min_level.map(LogLineFilter::new);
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
                if new_size > last_size {
                    if let Ok(mut f) = File::open(log_file) {
                        if f.seek(SeekFrom::Start(last_size)).is_ok() {
                            let to_read = (new_size - last_size) as usize;
                            let mut buf = vec![0u8; to_read];
                            if let Ok(n) = f.read(&mut buf) {
                                last_size += n as u64;
                                let text = String::from_utf8_lossy(&buf[..n]);
                                emit_follow_chunk(&text, &mut partial, filter.as_mut(), &mut io::stdout());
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
            let _ = writer.write_all(chunk.as_bytes());
            let _ = writer.flush();
        }
        Some(f) => {
            partial.push_str(chunk);
            if let Some(last_nl) = partial.rfind('\n') {
                let complete = partial[..last_nl].to_owned();
                let remainder = partial[last_nl + 1..].to_owned();
                *partial = remainder;
                let kept: Vec<&str> = complete.split('\n').filter(|l| f.accepts(l)).collect();
                if !kept.is_empty() {
                    let _ = writeln!(writer, "{}", kept.join("\n"));
                    let _ = writer.flush();
                }
            }
        }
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
}
