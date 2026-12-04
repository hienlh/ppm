//! `ppm schedule` (`b22b8718:src/cli/commands/schedule-cmd*.ts`): scheduled Claude agents (cron),
//! script schedules and prompts delivered into a chat. Every write goes through `/api/schedules` on
//! the running PPM that holds the database (or the same routes in this process when none does, after
//! the notice); reads come from the database, with what a process is doing asked of the server.
//! `add`/`edit`/`enable` are refused from an AI chat (advisory).
//!
//! Layout follows the reference: this file the reads and the small writes, `schedule_write.rs` for
//! `add`/`edit`, `schedule_template.rs` for `export`/`import`/`state`/`set-state`/`owners`.

use super::project_ctx::{
    api_request, open_db_readonly_if_present, table_exists, DEFAULT_TIMEOUT, C_CYAN, C_DIM, C_GREEN, C_RED,
    C_RESET, C_YELLOW,
};
use super::{schedule_template, schedule_write};
use crate::{
    basic::{appearance::js_trim, settings_config::js_number},
    cli::{
        client::{CliClient, CliContext},
        slice_d::{
            cmdr::{Cmd, Matches},
            js_field, js_truthy,
        },
    },
    schedules::store,
};
use rusqlite::Connection;
use serde_json::Value;
use std::{
    collections::HashMap,
    io::{IsTerminal, Read, Write},
};

pub(super) const C_BOLD: &str = "\x1b[1m";

/// `schedule-cmd-api.ts`'s `fail`: `✗ message` (this family does not use `Error:`).
pub(super) fn fail(msg: &str) -> ! {
    eprintln!("{C_RED}✗{C_RESET} {msg}");
    std::process::exit(1);
}

pub(super) fn family() -> Cmd {
    let schedule = schedule_write::add_and_edit(Cmd::new(
        "schedule",
        "Scheduled Claude agents (cron) and script schedules",
    ))
    .sub(Cmd::new("list", "List schedules").opt("--enabled-only", "Only enabled schedules"))
    .sub(Cmd::new("rm <id>", "Delete a schedule (cascades run history)").opt("-y, --yes", "Skip confirmation"))
    .sub(Cmd::new("enable <id>", "Enable a schedule. Refused from an AI chat (use schedule_save)."))
    .sub(Cmd::new("disable <id>", "Disable a schedule"))
    .sub(Cmd::new("run-now <id>", "Fire a schedule immediately (requires running PPM server)"))
    .sub(Cmd::new("runs <id>", "Show recent runs for a schedule").opt_default("--limit <n>", "Max rows", "\"20\""));
    schedule_template::commands(schedule)
}

pub(super) async fn run(ctx: CliContext, m: &Matches) {
    let leaf = m.path.last().cloned().unwrap_or_default();
    let id = m.arg(0).unwrap_or_default().to_owned();
    match leaf.as_str() {
        "add" => schedule_write::add(ctx, m).await,
        "edit" => schedule_write::edit(ctx, &id, m).await,
        "list" => list(ctx, m.flag("--enabled-only")).await,
        "rm" => remove(ctx, &id, m.flag("--yes")).await,
        "enable" => set_enabled(ctx, &id, true).await,
        "disable" => set_enabled(ctx, &id, false).await,
        "run-now" => run_now(ctx, &id).await,
        "runs" => runs(ctx, &id, m.value("--limit")).await,
        other => schedule_template::run(ctx, other, &id, m).await,
    }
}

// ---- reading the database

/// The database read-only; `None` when there is no file or no `schedules` table yet.
fn open_schedules_db(ctx: &CliContext) -> Option<Connection> {
    let db = open_db_readonly_if_present(ctx).unwrap_or_else(|e| fail(&e))?;
    table_exists(&db, "schedules").unwrap_or_else(|e| fail(&e)).then_some(db)
}

/// `Number(text)`: blank is 0, what is not a number is NaN.
pub(super) fn js_num(text: &str) -> f64 {
    let t = js_trim(text);
    match t {
        "" => 0.0,
        "Infinity" | "+Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        _ => match radix_literal(t) {
            Some(n) => n,
            None => js_number(t).unwrap_or_else(|| decimal_overflow(t)),
        },
    }
}

/// `0x…`, `0o…` and `0b…` (no sign, at least one digit) as the nearest double, whatever the number
/// of digits (past 53 bits the rest rounds to nearest, ties to even), Infinity once that reaches
/// 2^1024. Bun agrees except just under the tie at 2^1024 − 2^970, where it answers Infinity for
/// `0x` + (2^1024 − 2^970 − 1) and this answers `f64::MAX` (docs/deviations.md). `None` when `t` is
/// not such a prefix; NaN when the digits are wrong.
fn radix_literal(t: &str) -> Option<f64> {
    let (digits, bits_per_digit) = match t.get(..2)? {
        "0x" | "0X" => (&t[2..], 4u32),
        "0o" | "0O" => (&t[2..], 3),
        "0b" | "0B" => (&t[2..], 1),
        _ => return None,
    };
    if digits.is_empty() || !digits.chars().all(|c| c.is_digit(1 << bits_per_digit)) {
        return Some(f64::NAN);
    }
    let mut bits: Vec<bool> = Vec::with_capacity(digits.len() * bits_per_digit as usize);
    for c in digits.chars() {
        let d = c.to_digit(1 << bits_per_digit).unwrap_or(0);
        bits.extend((0..bits_per_digit).rev().map(|i| (d >> i) & 1 == 1));
    }
    let Some(first) = bits.iter().position(|b| *b) else { return Some(0.0) };
    let bits = &bits[first..];
    if bits.len() <= 64 {
        return Some(bits.iter().fold(0u64, |n, b| (n << 1) | u64::from(*b)) as f64);
    }
    // Past 64 bits: keep the top 53, round to nearest on the rest (ties to even), scale by 2^k.
    let mut mantissa = bits[..53].iter().fold(0u64, |n, b| (n << 1) | u64::from(*b));
    let (round, sticky) = (bits[53], bits[54..].iter().any(|b| *b));
    let exponent = bits.len() - 53;
    if exponent > 971 {
        return Some(f64::INFINITY);
    }
    if round && (sticky || mantissa & 1 == 1) {
        mantissa += 1;
    }
    // 2^exponent, exactly; a mantissa that carried to 2^53 at exponent 971 is 2^1024, infinite.
    Some(mantissa as f64 * f64::from_bits((1023 + exponent as u64) << 52))
}

/// `js_number` answers `None` both for NaN and for a decimal past what an f64 holds; the second is
/// ±Infinity in JavaScript (`Number("1e999")`).
fn decimal_overflow(t: &str) -> f64 {
    let body = t.strip_prefix(['+', '-']).unwrap_or(t);
    let shaped = body.starts_with(|c: char| c.is_ascii_digit() || c == '.')
        && !body.contains(|c: char| c == '_' || c.is_alphabetic() && c != 'e' && c != 'E');
    match t.parse::<f64>() {
        Ok(f) if shaped && f.is_infinite() => f,
        _ => f64::NAN,
    }
}

/// A double of 2^63 or more, or of -2^63 or less, is not a row id or a `LIMIT` SQLite can take.
const INT64_EDGE: f64 = 9_223_372_036_854_775_808.0;

/// What SQLite does with a JavaScript number bound to an integer column or a `LIMIT`: a whole number
/// inside int64 is that integer (even past 2^53, where a double still names it exactly); anything
/// else — fractional, infinite, NaN, out of range — is no integer.
fn as_sqlite_int(n: f64) -> Option<i64> {
    (n.is_finite() && n.fract() == 0.0 && n > -INT64_EDGE && n < INT64_EDGE).then_some(n as i64)
}

/// `db.getSchedule(Number(id))`: only a whole number inside int64 can name a row.
fn find_schedule(ctx: &CliContext, id: &str) -> Option<Value> {
    let n = as_sqlite_int(js_num(id))?;
    let db = open_schedules_db(ctx)?;
    store::get(&db, n).unwrap_or_else(|e| fail(&e.to_string()))
}

/// `getSchedule` or `✗ Schedule not found: <id>` (the id as typed).
pub(super) fn schedule_or_fail(ctx: &CliContext, id: &str) -> Value {
    find_schedule(ctx, id).unwrap_or_else(|| fail(&format!("Schedule not found: {id}")))
}

// ---- text helpers

/// `s.slice(0, n)` counts UTF-16 code units, never bytes.
pub(super) fn slice16(s: &str, n: usize) -> String {
    let units: Vec<u16> = s.encode_utf16().take(n).collect();
    String::from_utf16_lossy(&units)
}

/// `x.toFixed(digits)`: the larger neighbour on an exact tie (Rust's own formatter takes the even one).
pub(super) fn to_fixed(x: f64, digits: usize) -> String {
    let neg = x < 0.0 || (x == 0.0 && x.is_sign_negative());
    let a = x.abs();
    let scale = 10f64.powi(digits as i32);
    // An exact tie has at most `digits + 1` decimals, so `a * 2^(digits+1)` is a whole number.
    let tie = a < 1e15 && (a * 2f64.powi(digits as i32 + 1)).fract() == 0.0 && (a * scale).fract() == 0.5;
    let text = if tie {
        let n = (a * scale).floor() as u64 + 1;
        let unit = 10u64.pow(digits as u32);
        format!("{}.{:0width$}", n / unit, n % unit, width = digits)
    } else {
        format!("{a:.digits$}")
    };
    if neg {
        format!("-{text}")
    } else {
        text
    }
}

// ---- list

/// What a script schedule's process is doing, in a few words; empty when there is nothing to say.
fn status_text(s: &Value) -> String {
    match s["state"].as_str() {
        Some("running") => format!(
            "{C_GREEN}running{C_RESET}{}",
            if js_truthy(&s["pid"]) { format!(" (pid {})", js_field(s, "pid")) } else { String::new() }
        ),
        Some("restarting") => format!(
            "{C_YELLOW}restarting{}{C_RESET}",
            if js_truthy(&s["restartAt"]) { format!(" at {}", locale_time(&js_field(s, "restartAt"))) } else { String::new() }
        ),
        Some("failed") => format!(
            "{C_RED}failed{C_RESET}{}",
            if js_truthy(&s["lastError"]) {
                let err = js_field(s, "lastError");
                format!(": {}", slice16(err.split('\n').next().unwrap_or(""), 80))
            } else {
                String::new()
            }
        ),
        Some("blocked") => format!("{C_RED}blocked{C_RESET}: previous process (pid {}) is still running", js_field(s, "pid")),
        Some(state @ ("starting" | "stopping")) => format!("{C_YELLOW}{state}{C_RESET}"),
        _ => String::new(),
    }
}

/// `new Date(iso).toLocaleTimeString()` in en-US (`3:04:05 PM`), in the machine's time zone.
fn locale_time(iso: &str) -> String {
    match chrono::DateTime::parse_from_rfc3339(iso) {
        Ok(t) => t.with_timezone(&chrono::Local).format("%-I:%M:%S %p").to_string(),
        Err(_) => "Invalid Date".into(),
    }
}

async fn list(ctx: CliContext, enabled_only: bool) {
    let sql = if enabled_only { "SELECT * FROM schedules WHERE enabled = 1 ORDER BY id" } else { "SELECT * FROM schedules ORDER BY id" };
    // Each row with its newest run's status, read before anything is awaited.
    let rows: Vec<(Value, Option<String>)> = match open_schedules_db(&ctx) {
        Some(db) => store::query(&db, sql, [])
            .unwrap_or_else(|e| fail(&e.to_string()))
            .into_iter()
            .map(|s| {
                let last = s["id"].as_i64().and_then(|id| store::runs(&db, id, 1).ok()).and_then(|r| r.into_iter().next());
                (s, last.map(|r| js_field(&r, "status")))
            })
            .collect(),
        None => Vec::new(),
    };
    if rows.is_empty() {
        println!("{C_DIM}No schedules.{C_RESET}");
        return;
    }
    // What the processes are doing is only known to the server; without one, the list says less.
    let mut client = CliClient::new(ctx);
    let live: Option<HashMap<i64, Value>> = client
        .request("GET", "/schedules", None, DEFAULT_TIMEOUT)
        .await
        .ok()
        .and_then(|v| v.as_array().map(|a| a.iter().filter_map(|v| Some((v["id"].as_i64()?, v["status"].clone()))).collect()));
    for (s, last) in rows {
        let status = if js_truthy(&s["enabled"]) { format!("{C_GREEN}enabled{C_RESET}") } else { format!("{C_DIM}disabled{C_RESET}") };
        let last = last.map_or_else(|| "never run".to_owned(), |st| format!("last: {st}"));
        let kind = match s["kind"].as_str() {
            Some("script") => format!("script/{}", js_field(&s, "mode")),
            Some("session") => if js_truthy(&s["recurring"]) { "session" } else { "session/once" }.to_owned(),
            _ => "prompt".to_owned(),
        };
        let zone = if js_truthy(&s["timezone"]) { format!(" {}", js_field(&s, "timezone")) } else { String::new() };
        let when = if s["mode"] == "always-on" {
            String::new()
        } else {
            let next = if s["next_fire_at"].is_null() { "—".to_owned() } else { js_field(&s, "next_fire_at") };
            format!("  {C_CYAN}{}{C_RESET}{zone}  next: {next}", js_field(&s, "cron_expr"))
        };
        let doing = live
            .as_ref()
            .and_then(|m| s["id"].as_i64().and_then(|id| m.get(&id)))
            .map(status_text)
            .unwrap_or_default();
        // A session schedule names its chat; why it stopped firing, or that a fire waits for the chat to be idle.
        let session = if s["kind"] == "session" {
            let why = if js_truthy(&s["paused_reason"]) {
                format!("  {C_YELLOW}paused: {}{C_RESET}", js_field(&s, "paused_reason"))
            } else if js_truthy(&s["pending_since"]) {
                format!("  {C_YELLOW}waiting since {}{C_RESET}", js_field(&s, "pending_since"))
            } else {
                String::new()
            };
            format!("  session: {}{why}", js_field(&s, "target_session_id"))
        } else {
            String::new()
        };
        println!(
            "{C_BOLD}#{}{C_RESET} {}  {kind}{when}  {status}{}{session}  {C_DIM}{last} · {}{C_RESET}",
            js_field(&s, "id"),
            js_field(&s, "name"),
            if doing.is_empty() { String::new() } else { format!("  {doing}") },
            js_field(&s, "project_path"),
        );
    }
}

// ---- rm

/// What `@inquirer/prompts`' `confirm` writes while it reads piped input: the question, a redraw
/// per key typed, and a last line with the answer. Anything not starting with `n` or `N` is yes.
struct Confirm<'a> {
    message: &'a str,
}

impl Confirm<'_> {
    fn question(&self) -> String {
        format!("\x1b[34m?\x1b[39m \x1b[1m{}\x1b[22m \x1b[2m(Y/n)\x1b[22m", self.message)
    }

    /// The column after the question and its trailing space.
    fn base(&self) -> usize {
        2 + self.message.chars().count() + 1 + 5 + 2
    }

    fn answered(&self, yes: bool) -> String {
        let word = if yes { "Yes" } else { "No" };
        format!("\x1b[32m✔\x1b[39m \x1b[1m{}\x1b[22m \x1b[36m{word}\x1b[39m", self.message)
    }

    fn typed(&self, line: &str) -> String {
        let col = self.base() + line.chars().count();
        format!("\x1b[{col}G\x1b[2K\x1b[G{} {line}\x1b[{col}G", self.question())
    }

    /// Enter. The cursor goes back to the question's end first, unless nothing was typed and it is
    /// still there.
    fn done(&self, yes: bool, typed_any: bool) -> String {
        let col = 2 + self.message.chars().count() + 1 + if yes { 3 } else { 2 } + 1;
        let back = if typed_any { format!("\x1b[{}G", self.base()) } else { String::new() };
        format!("{back}\x1b[2K\x1b[G{}\x1b[{col}G\n\x1b[?25h", self.answered(yes))
    }

    /// `/^(y|yes)/i` is yes, `/^(n|no)/i` is no, and Enter on anything else takes the default, yes.
    fn verdict(line: &str) -> bool {
        !line.starts_with(['n', 'N'])
    }
}

/// `confirm({ message })`; `None` when the input ended before Enter (the command then just ends).
fn confirm(message: &str, input: &mut impl Read, out: &mut impl Write, interactive: bool) -> Option<bool> {
    let c = Confirm { message };
    let _ = write!(out, "{}\x1b[{}G", c.question(), c.base());
    let _ = out.flush();
    let mut line = String::new();
    let mut bytes = input.bytes();
    let mut pending: Vec<u8> = Vec::new();
    loop {
        let Some(Ok(b)) = bytes.next() else { return None };
        pending.push(b);
        let Ok(text) = std::str::from_utf8(&pending) else { continue };
        let ch = text.chars().next()?;
        pending.clear();
        if ch == '\n' || ch == '\r' {
            let yes = Confirm::verdict(&line);
            if interactive {
                // The terminal echoed the line and its newline: redraw the question as answered above it.
                let _ = write!(out, "\x1b[1A\x1b[2K\x1b[G{}\n", c.answered(yes));
            } else {
                let _ = write!(out, "{}", c.done(yes, !line.is_empty()));
            }
            let _ = out.flush();
            return Some(yes);
        }
        line.push(ch);
        if !interactive {
            let _ = write!(out, "{}", c.typed(&line));
            let _ = out.flush();
        }
    }
}

async fn remove(ctx: CliContext, id: &str, yes: bool) {
    let s = schedule_or_fail(&ctx, id);
    if !yes {
        let message = format!("Delete schedule #{id} \"{}\" and its run history?", js_field(&s, "name"));
        let interactive = std::io::stdin().is_terminal();
        match confirm(&message, &mut std::io::stdin().lock(), &mut std::io::stdout().lock(), interactive) {
            Some(true) => {}
            Some(false) => return,
            None => std::process::exit(0),
        }
    }
    let mut client = CliClient::new(ctx);
    // The row's own number: the reference's routes read the path with `Number()`, so `1.0` finds it too.
    write_call(&mut client, "DELETE", &format!("/schedules/{}", js_field(&s, "id")), None).await;
    println!("{C_GREEN}✓{C_RESET} Schedule #{id} deleted");
}

// ---- enable / disable / run-now / runs

/// `scheduleWrite`: the route on the server that holds the database, else the same route here
/// after the notice; any other failure ends the command.
pub(super) async fn write_call(client: &mut CliClient, method: &str, path: &str, body: Option<Value>) -> Value {
    match api_request(client, method, path, body, DEFAULT_TIMEOUT).await {
        Ok(v) => v,
        Err(e) => fail(&e.to_string()),
    }
}

/// `serverApi`, failing the command on any error: only the server can start or stop a process.
pub(super) async fn server_call(client: &mut CliClient, method: &str, path: &str, body: Option<Value>) -> Value {
    match client.request(method, path, body, DEFAULT_TIMEOUT).await {
        Ok(v) => v,
        Err(e) => fail(&e.to_string()),
    }
}

async fn set_enabled(ctx: CliContext, id: &str, enabling: bool) {
    if enabling {
        schedule_write::refuse_in_ai_chat("enable");
    }
    let s = schedule_or_fail(&ctx, id);
    let mut client = CliClient::new(ctx);
    // The route's rules: turning one on works out its next fire, refuses a script missing inputs,
    // and clears a session schedule's pause (refused while its chat still cannot take it).
    write_call(&mut client, "PATCH", &format!("/schedules/{}", js_field(&s, "id")), Some(serde_json::json!({ "enabled": enabling }))).await;
    println!("{C_GREEN}✓{C_RESET} Schedule #{id} {}d", if enabling { "enable" } else { "disable" });
}

async fn run_now(ctx: CliContext, id: &str) {
    let mut client = CliClient::new(ctx);
    let data = server_call(&mut client, "POST", &format!("/schedules/{id}/run-now"), None).await;
    // A script tick keeps a run only if it has something to show, so it has no number yet.
    if !data["runId"].is_null() {
        println!("{C_GREEN}✓{C_RESET} Run {C_BOLD}#{}{C_RESET} started", js_field(&data, "runId"));
    } else {
        let always_on = find_schedule(client.context(), id).is_some_and(|s| s["mode"] == "always-on");
        println!(
            "{C_GREEN}✓{C_RESET} Schedule #{id} {}",
            if always_on { "restarting" } else { "tick started" }
        );
    }
    if js_truthy(&data["wasRunning"]) && !data["runId"].is_null() {
        println!("{C_YELLOW}⚠{C_RESET} A previous run was still active — both now run concurrently");
    }
}

async fn runs(ctx: CliContext, id: &str, limit: Option<&str>) {
    let s = schedule_or_fail(&ctx, id);
    // `Number(opts.limit) || 20`
    let n = js_num(limit.unwrap_or("20"));
    let n = if n.is_nan() || n == 0.0 { 20.0 } else { n };
    // SQLite refuses a LIMIT that is fractional, infinite or past int64; the reference lets that
    // error escape.
    let Some(n) = as_sqlite_int(n) else { fail("datatype mismatch") };
    let rows = open_schedules_db(&ctx)
        .map(|db| store::runs(&db, s["id"].as_i64().unwrap_or(0), n).unwrap_or_else(|e| fail(&e.to_string())))
        .unwrap_or_default();
    if rows.is_empty() {
        println!("{C_DIM}No runs yet.{C_RESET}");
        return;
    }
    for r in rows {
        let status = js_field(&r, "status");
        let color = match status.as_str() {
            "done" => C_GREEN,
            "error" => C_RED,
            "running" => C_YELLOW,
            _ => C_DIM,
        };
        let cost = r["cost_usd"].as_f64().map(|c| format!(" ${}", to_fixed(c, 4))).unwrap_or_default();
        let err_head = if js_truthy(&r["error"]) {
            format!(" {C_RED}{}{C_RESET}", slice16(&js_field(&r, "error"), 80))
        } else {
            String::new()
        };
        let ended = if r["ended_at"].is_null() { "…".to_owned() } else { js_field(&r, "ended_at") };
        println!(
            "{C_BOLD}#{}{C_RESET} {color}{status}{C_RESET}  {} → {ended}{cost}{err_head}",
            js_field(&r, "id"),
            js_field(&r, "started_at"),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn to_fixed_takes_the_larger_neighbour_on_an_exact_tie_like_javascript() {
        assert_eq!(to_fixed(0.03125, 4), "0.0313");
        assert_eq!(to_fixed(0.5, 4), "0.5000");
        assert_eq!(to_fixed(1.00005, 4), "1.0001");
        assert_eq!(to_fixed(0.0, 4), "0.0000");
        assert_eq!(to_fixed(-0.00001, 4), "-0.0000");
        assert_eq!(to_fixed(12.0, 4), "12.0000");
        assert_eq!(to_fixed(0.00015625, 4), "0.0002");
    }

    #[test]
    fn slice16_counts_utf16_units_not_bytes() {
        assert_eq!(slice16("héllo", 2), "hé");
        assert_eq!(slice16("😀😀", 2), "😀");
        assert_eq!(slice16("😀😀", 1), "\u{FFFD}");
        assert_eq!(slice16("abc", 80), "abc");
    }

    #[test]
    fn js_num_reads_blank_as_zero_and_text_as_nan() {
        assert_eq!(js_num(""), 0.0);
        assert_eq!(js_num("  7 "), 7.0);
        assert_eq!(js_num("0x10"), 16.0);
        assert!(js_num("abc").is_nan());
        assert!(js_num("1_0").is_nan());
        assert_eq!(js_num("-Infinity"), f64::NEG_INFINITY);
    }

    #[test]
    fn js_num_reads_a_number_too_big_for_a_double_as_infinity() {
        assert_eq!(js_num("1e999"), f64::INFINITY);
        assert_eq!(js_num("-1e999"), f64::NEG_INFINITY);
        assert_eq!(js_num(&"9".repeat(400)), f64::INFINITY);
        assert!(js_num("0xg").is_nan());
        assert!(js_num("-0x10000000000000000").is_nan());
        assert!(js_num("0x+10").is_nan());
        assert!(js_num("1e").is_nan());
    }

    #[test]
    fn js_num_reads_a_long_radix_literal_as_the_nearest_double_and_infinity_above_f64_max() {
        let two64 = 18_446_744_073_709_551_616.0_f64;
        assert_eq!(js_num("0x10000000000000000"), two64);
        assert_eq!(js_num("0o2000000000000000000000"), two64);
        assert_eq!(js_num(&format!("0b1{}", "0".repeat(64))), two64);
        // 2^64 + 2^11 is a tie between 2^64 and 2^64 + 2^12 and goes to the even one; one bit more rounds up.
        assert_eq!(js_num("0x10000000000000800"), two64);
        assert_eq!(js_num("0x10000000000000801"), two64 + 4096.0);
        assert_eq!(js_num("0x10000000000001800"), two64 + 8192.0);
        assert_eq!(js_num("0X00000000000000000000000000000000000000000000ff"), 255.0);
        assert_eq!(js_num("0b0"), 0.0);
        assert_eq!(js_num(&format!("0x1{}", "0".repeat(255))), 2f64.powi(1020));
        assert_eq!(js_num(&format!("0x{}", "f".repeat(255))), 2f64.powi(1020));
        assert_eq!(js_num(&format!("0x7{}", "f".repeat(255))), 2f64.powi(1023));
        // f64::MAX is 53 ones then 971 zeros; the tie to 2^1024 is 2^969 further on and goes to
        // infinity. Pinned: the integer one below the tie is f64::MAX here (Bun says Infinity).
        let max = format!("{}{}", "1".repeat(53), "0".repeat(971));
        assert_eq!(js_num(&format!("0b{max}")), f64::MAX);
        assert_eq!(js_num(&format!("0x{}8{}", "f".repeat(13), "0".repeat(242))), f64::MAX);
        let below_tie = format!("{}0{}", "1".repeat(53), "1".repeat(970));
        assert_eq!(js_num(&format!("0b{below_tie}")), f64::MAX);
        let tie = format!("{}1{}", "1".repeat(53), "0".repeat(970));
        assert_eq!(js_num(&format!("0b{tie}")), f64::INFINITY);
        assert_eq!(js_num(&format!("0x{}", "f".repeat(256))), f64::INFINITY);
        assert_eq!(js_num(&format!("0x1{}", "0".repeat(256))), f64::INFINITY);
    }

    #[test]
    fn as_sqlite_int_takes_whole_numbers_inside_int64_only() {
        assert_eq!(as_sqlite_int(9_007_199_254_740_992.0), Some(9_007_199_254_740_992));
        assert_eq!(as_sqlite_int(-0.0), Some(0));
        // SQLite keeps a REAL of exactly -2^63 a REAL, which a LIMIT refuses.
        assert_eq!(as_sqlite_int(-9_223_372_036_854_775_808.0), None);
        assert_eq!(as_sqlite_int(9_223_372_036_854_774_784.0), Some(9_223_372_036_854_774_784));
        assert_eq!(as_sqlite_int(9_223_372_036_854_775_808.0), None);
        assert_eq!(as_sqlite_int(1.5), None);
        assert_eq!(as_sqlite_int(f64::INFINITY), None);
        assert_eq!(as_sqlite_int(f64::NAN), None);
    }

    #[test]
    fn status_text_says_what_a_process_is_doing() {
        let s = |v: Value| status_text(&v);
        assert_eq!(s(json!({"state":"idle"})), "");
        assert_eq!(s(json!({"state":"running","pid":42})), format!("{C_GREEN}running{C_RESET} (pid 42)"));
        assert_eq!(s(json!({"state":"running","pid":null})), format!("{C_GREEN}running{C_RESET}"));
        assert_eq!(s(json!({"state":"starting"})), format!("{C_YELLOW}starting{C_RESET}"));
        assert_eq!(
            s(json!({"state":"failed","lastError":"boom\nsecond line"})),
            format!("{C_RED}failed{C_RESET}: boom")
        );
        assert_eq!(
            s(json!({"state":"blocked","pid":7})),
            format!("{C_RED}blocked{C_RESET}: previous process (pid 7) is still running")
        );
        assert_eq!(s(json!({"state":"restarting","restartAt":null})), format!("{C_YELLOW}restarting{C_RESET}"));
        assert!(s(json!({"state":"restarting","restartAt":"nope"})).contains("at Invalid Date"));
    }

    fn ask(message: &str, input: &str) -> (Option<bool>, String) {
        let mut out = Vec::new();
        let answer = confirm(message, &mut input.as_bytes(), &mut out, false);
        (answer, String::from_utf8(out).unwrap())
    }

    #[test]
    fn confirm_writes_what_inquirer_writes_for_piped_input() {
        let message = "Delete schedule #1 \"daily\" and its run history?";
        // Recorded from `ppm schedule rm 1` on b22b8718 with the input piped.
        let (yes, out) = ask(message, "y\n");
        assert_eq!(yes, Some(true));
        assert_eq!(
            out,
            "\u{1b}[34m?\u{1b}[39m \u{1b}[1mDelete schedule #1 \"daily\" and its run history?\u{1b}[22m \u{1b}[2m(Y/n)\u{1b}[22m\u{1b}[57G\
             \u{1b}[58G\u{1b}[2K\u{1b}[G\u{1b}[34m?\u{1b}[39m \u{1b}[1mDelete schedule #1 \"daily\" and its run history?\u{1b}[22m \u{1b}[2m(Y/n)\u{1b}[22m y\u{1b}[58G\
             \u{1b}[57G\u{1b}[2K\u{1b}[G\u{1b}[32m✔\u{1b}[39m \u{1b}[1mDelete schedule #1 \"daily\" and its run history?\u{1b}[22m \u{1b}[36mYes\u{1b}[39m\u{1b}[54G\n\u{1b}[?25h"
        );
        let (no, out) = ask(message, "no\n");
        assert_eq!(no, Some(false));
        assert!(out.contains("\u{1b}[59G\u{1b}[2K\u{1b}[G") && out.ends_with("\u{1b}[36mNo\u{1b}[39m\u{1b}[53G\n\u{1b}[?25h"), "{out:?}");
        // Enter on nothing: the cursor is already at the question's end, so it is not moved there again.
        let (enter, out) = ask(message, "\n");
        assert_eq!(enter, Some(true));
        assert_eq!(
            out,
            "\u{1b}[34m?\u{1b}[39m \u{1b}[1mDelete schedule #1 \"daily\" and its run history?\u{1b}[22m \u{1b}[2m(Y/n)\u{1b}[22m\u{1b}[57G\
             \u{1b}[2K\u{1b}[G\u{1b}[32m✔\u{1b}[39m \u{1b}[1mDelete schedule #1 \"daily\" and its run history?\u{1b}[22m \u{1b}[36mYes\u{1b}[39m\u{1b}[54G\n\u{1b}[?25h"
        );
        assert_eq!(ask(message, "x\n").0, Some(true));
        assert_eq!(ask(message, "N\n").0, Some(false));
        // Input that ends before Enter answers nothing: only the question and the redraws are written.
        let (none, out) = ask(message, "y");
        assert_eq!(none, None);
        assert!(out.ends_with("(Y/n)\u{1b}[22m y\u{1b}[58G"), "{out:?}");
        let (none, out) = ask(message, "");
        assert_eq!(none, None);
        assert!(out.ends_with("(Y/n)\u{1b}[22m\u{1b}[57G"), "{out:?}");
    }
}
