//! One log record per line, `[time] [LEVEL] [tag] message`: the format the reference's `logger.ts` writes into `ppm.log`
//! and `logs/index.rs` reads back, so the Logs window, `ppm_logs_search` and the issues sort can tell each line's time,
//! level and area. Before this, most lines went out as a bare `eprintln!("[tag] …")`, which the index folds into the
//! record above it.
//!
//! The server, the supervisor, the edge and the share host call `use_records()` when they start: their stderr is
//! `ppm.log`. Anywhere else (a CLI command running a service in-process, a test) a line keeps exactly the text the
//! `eprintln!` it replaced printed, so a command's stderr does not change.
//!
//! A line below the threshold is dropped before anything is formatted. The threshold is `PPM_LOG_LEVEL` when that is set
//! (for the life of the process), else the `log_level` config row (read when the server starts and applied again when
//! it is written), else `info`: the reference's order.
//!
//! Each line costs one `write` on stderr, built in memory first; the `eprintln!` it replaced made one per piece of its
//! format string (stderr is unbuffered).
use std::{
    fmt::{self, Write as _},
    io::Write,
    sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed},
};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[repr(u8)]
pub enum Level {
    Debug = 0,
    Info = 1,
    Warn = 2,
    Error = 3,
    Fatal = 4,
}

impl Level {
    pub fn name(self) -> &'static str {
        match self {
            Level::Debug => "DEBUG",
            Level::Info => "INFO",
            Level::Warn => "WARN",
            Level::Error => "ERROR",
            Level::Fatal => "FATAL",
        }
    }

    /// `parseLogLevel`: `" Warn "` is `warn`; anything else is no level.
    pub fn parse(raw: &str) -> Option<Level> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "debug" => Some(Level::Debug),
            "info" => Some(Level::Info),
            "warn" => Some(Level::Warn),
            "error" => Some(Level::Error),
            "fatal" => Some(Level::Fatal),
            _ => None,
        }
    }
}

pub const LOG_LEVEL_ENV: &str = "PPM_LOG_LEVEL";
const UNSET: u8 = u8::MAX;
static THRESHOLD: AtomicU8 = AtomicU8::new(UNSET);
static PINNED_BY_ENV: AtomicBool = AtomicBool::new(false);
static RECORDS: AtomicBool = AtomicBool::new(false);

fn threshold() -> u8 {
    let t = THRESHOLD.load(Relaxed);
    if t != UNSET {
        return t;
    }
    let from_env = std::env::var(LOG_LEVEL_ENV).ok().and_then(|v| Level::parse(&v));
    if from_env.is_some() {
        PINNED_BY_ENV.store(true, Relaxed);
    }
    let _ = THRESHOLD.compare_exchange(UNSET, from_env.unwrap_or(Level::Info) as u8, Relaxed, Relaxed);
    THRESHOLD.load(Relaxed)
}

/// Whether a line at `level` would be written.
#[inline]
pub fn enabled(level: Level) -> bool {
    level as u8 >= threshold()
}

/// The `log_level` config row's value (`None` or anything unknown means `info`), unless `PPM_LOG_LEVEL` pinned one.
pub fn apply_config_level(value: Option<&str>) {
    threshold();
    if PINNED_BY_ENV.load(Relaxed) {
        return;
    }
    let next = value.and_then(Level::parse).unwrap_or(Level::Info);
    let from = THRESHOLD.swap(next as u8, Relaxed);
    if from != next as u8 {
        // On record whatever the two thresholds are, as the reference does.
        let from = [Level::Debug, Level::Info, Level::Warn, Level::Error, Level::Fatal].into_iter().find(|l| *l as u8 == from);
        emit(Level::Info, "logger", "[logger] ", format_args!("Log level {} → {}", from.map_or("info", |l| l.name()).to_lowercase(), next.name().to_lowercase()));
    }
}

/// From now on this process writes records: its stderr is `ppm.log`.
pub fn use_records() {
    RECORDS.store(true, Relaxed);
}

/// Every panic also leaves a `FATAL [panic]` record, before the standard hook prints its own lines. A process started
/// detached (the supervisor the Windows watchdog starts, a server the supervisor starts) has no console, so a panic that
/// ends it would otherwise leave nothing that the Logs window can place in time. Installed once, first thing in `main`,
/// for every mode; it writes a record only once the process writes records (its stderr is `ppm.log`).
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if RECORDS.load(Relaxed) {
            write_line(&mut std::io::stderr().lock(), &panic_record(now_ms(), info));
        }
        previous(info);
    }));
}

fn panic_record(ms: i64, info: &std::panic::PanicHookInfo<'_>) -> String {
    let payload = info
        .payload()
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| info.payload().downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "(non-string payload)".to_owned());
    let at = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
    let thread = std::thread::current().name().unwrap_or("unnamed").to_owned();
    record_line(
        ms,
        Level::Fatal,
        "panic",
        format_args!("pid {} thread '{thread}' panicked at {at}: {payload}", std::process::id()),
    )
}

/// One line on stderr: a record in a process that writes records, else `console_prefix` + the message, which is what
/// the replaced `eprintln!` printed.
pub fn emit(level: Level, tag: &str, console_prefix: &str, msg: fmt::Arguments) {
    let line = if RECORDS.load(Relaxed) { record_line(now_ms(), level, tag, msg) } else { console_line(console_prefix, msg) };
    write_line(&mut std::io::stderr().lock(), &line);
}

/// The whole line in one `write_all`, so lines from two threads never interleave and a line costs one syscall.
pub(crate) fn write_line<W: Write>(w: &mut W, line: &str) {
    let _ = w.write_all(line.as_bytes());
}

/// `[2026-12-09T03:20:31.466Z] [WARN] [notify] message\n`; no `[tag] ` when the tag is empty.
pub(crate) fn record_line(ms: i64, level: Level, tag: &str, msg: fmt::Arguments) -> String {
    let mut line = String::with_capacity(64 + tag.len());
    line.push('[');
    push_iso_millis(&mut line, ms);
    line.push_str("] [");
    line.push_str(level.name());
    line.push_str("] ");
    if !tag.is_empty() {
        line.push('[');
        line.push_str(tag);
        line.push_str("] ");
    }
    // Secrets are masked in the file's copy only, as `formatLogLine` does with `redactSecrets` (the same rules).
    line.push_str(&crate::basic::system_procs::redact_secrets(&msg.to_string()));
    line.push('\n');
    line
}

/// A line that continues the record above it (a stack frame, the rest of an object): it has no head of its own, so the
/// Logs window keeps it with that record. Its text is the replaced `eprintln!`'s.
pub fn emit_continuation(console_prefix: &str, msg: fmt::Arguments) {
    write_line(&mut std::io::stderr().lock(), &continuation_line(RECORDS.load(Relaxed), console_prefix, msg));
}

/// In a process that writes records the line goes into `ppm.log`, so its secrets are masked: by the record's rules, and
/// by the log reader's (`logs::redact`), which also know a secret in a JSON field (`"token": "…"`), the shape a
/// continuation line often has.
pub(crate) fn continuation_line(records: bool, prefix: &str, msg: fmt::Arguments) -> String {
    if !records {
        return console_line(prefix, msg);
    }
    let masked = crate::logs::redact::redact_secrets_only(&crate::basic::system_procs::redact_secrets(&msg.to_string()));
    let mut line = String::with_capacity(prefix.len() + masked.len() + 1);
    line.push_str(prefix);
    line.push_str(&masked);
    line.push('\n');
    line
}

pub(crate) fn console_line(prefix: &str, msg: fmt::Arguments) -> String {
    let mut line = String::with_capacity(64 + prefix.len());
    line.push_str(prefix);
    let _ = line.write_fmt(msg);
    line.push('\n');
    line
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// `new Date(ms).toISOString()` for the years a log can hold (1970-9999), without a calendar library: days to a civil
/// date as in Howard Hinnant's `civil_from_days`.
fn push_iso_millis(out: &mut String, ms: i64) {
    let ms = ms.max(0);
    let (days, rem) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let _ = write!(
        out,
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3_600_000,
        rem / 60_000 % 60,
        rem / 1000 % 60,
        rem % 1000
    );
}

/// `plog!(Warn, "tag", "<what the replaced eprintln! printed before the message>", "message {}", args…)`.
/// The arguments are evaluated once, and only when the level is on.
macro_rules! plog {
    ($lv:ident, $tag:expr, $con:expr, $fmt:literal $($rest:tt)*) => {
        if $crate::plog::enabled($crate::plog::Level::$lv) {
            $crate::plog::emit($crate::plog::Level::$lv, $tag, $con, format_args!($fmt $($rest)*));
        }
    };
}

/// `log_warn!("notify", "delivery of {kind} failed: {}", e)` for what was `eprintln!("[notify] delivery of …")`.
macro_rules! log_debug {
    ($tag:literal, $fmt:literal $($rest:tt)*) => { plog!(Debug, $tag, concat!("[", $tag, "] "), $fmt $($rest)*) };
}
macro_rules! log_info {
    ($tag:literal, $fmt:literal $($rest:tt)*) => { plog!(Info, $tag, concat!("[", $tag, "] "), $fmt $($rest)*) };
}
macro_rules! log_warn {
    ($tag:literal, $fmt:literal $($rest:tt)*) => { plog!(Warn, $tag, concat!("[", $tag, "] "), $fmt $($rest)*) };
}
macro_rules! log_error {
    ($tag:literal, $fmt:literal $($rest:tt)*) => { plog!(Error, $tag, concat!("[", $tag, "] "), $fmt $($rest)*) };
}
macro_rules! log_fatal {
    ($tag:literal, $fmt:literal $($rest:tt)*) => { plog!(Fatal, $tag, concat!("[", $tag, "] "), $fmt $($rest)*) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logs::index::{index_for, Format, LV_ERROR, SOURCES};

    #[test]
    fn a_panic_becomes_one_fatal_record_with_its_place_and_message() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let sink = seen.clone();
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| *sink.lock().unwrap() = panic_record(1_765_250_431_466, info)));
        let _ = std::thread::Builder::new().name("probe".into()).spawn(|| panic!("boom {}", 7)).unwrap().join();
        std::panic::set_hook(previous);
        let line = seen.lock().unwrap().clone();
        assert!(line.starts_with("[2025-12-09T03:20:31.466Z] [FATAL] [panic] pid "), "{line}");
        assert!(line.contains("thread 'probe' panicked at ") && line.contains("plog.rs:") && line.ends_with(": boom 7\n"), "{line}");
    }

    #[test]
    fn a_record_is_the_reference_format() {
        let ms = 1_765_250_431_466; // 2025-12-09T03:20:31.466Z
        let kind = "approval";
        assert_eq!(record_line(ms, Level::Warn, "notify", format_args!("delivery of {kind} failed: {}", "boom")), "[2025-12-09T03:20:31.466Z] [WARN] [notify] delivery of approval failed: boom\n");
        assert_eq!(record_line(ms, Level::Error, "", format_args!("x")), "[2025-12-09T03:20:31.466Z] [ERROR] x\n");
        assert_eq!(console_line("[notify] ", format_args!("delivery of {kind} failed")), "[notify] delivery of approval failed\n");
    }

    #[test]
    fn a_record_masks_secrets_in_its_message_as_the_reference_does() {
        // `formatLogLine` runs `redactSecrets` over the message; the console copy stays as it was.
        let ms = 1_765_250_431_466;
        let key = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz";
        assert_eq!(
            record_line(ms, Level::Warn, "proxy", format_args!("retry token={key} with Bearer abc.def via postgres://me:hunter2@db")),
            "[2025-12-09T03:20:31.466Z] [WARN] [proxy] retry token=[REDACTED] with Bearer [REDACTED] via postgres://me:[REDACTED]@db\n"
        );
        assert_eq!(record_line(ms, Level::Info, "Token", format_args!("plain")), "[2025-12-09T03:20:31.466Z] [INFO] [Token] plain\n", "only the message");
        assert_eq!(console_line("[proxy] ", format_args!("token={key}")), format!("[proxy] token={key}\n"));
    }

    #[test]
    fn a_continuation_line_never_carries_a_secret_into_the_file() {
        // A JSON field alone on its line (the rest of an object the SDK host printed), and a stack frame holding a key.
        let value = "abcdefghijklmnopqrstuvwx";
        let json = continuation_line(true, "[sdk-host] ", format_args!("  \"token\": \"{value}\","));
        assert!(!json.contains(value) && json.starts_with("[sdk-host]   \"token\": \"") && json.ends_with('\n'), "{json}");
        let key = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz";
        let frame = continuation_line(true, "[sdk-host] ", format_args!("    at call (api_key={key})"));
        assert!(!frame.contains(key), "{frame}");
        assert_eq!(continuation_line(true, "[sdk-host] ", format_args!("    at run (node:internal/x.js:1:2)")), "[sdk-host]     at run (node:internal/x.js:1:2)\n");
        // Outside a process that writes records, the line is what `eprintln!` printed.
        assert_eq!(continuation_line(false, "[sdk-host] ", format_args!("  \"token\": \"{value}\"")), format!("[sdk-host]   \"token\": \"{value}\"\n"));
    }

    #[test]
    fn the_time_matches_chrono_across_leap_years_and_ends_of_months() {
        for ms in [0_i64, 951_782_400_000, 951_868_799_999, 1_709_164_800_123, 4_102_444_799_999, 1_765_250_431_466, 253_402_300_799_999] {
            let mut ours = String::new();
            push_iso_millis(&mut ours, ms);
            let theirs = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms).unwrap().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
            assert_eq!(ours, theirs, "{ms}");
        }
    }

    /// Counts `write` calls, the syscalls a line costs on unbuffered stderr.
    struct Writes(usize, Vec<u8>);
    impl Write for Writes {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += 1;
            self.1.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_line_costs_one_write_where_eprintln_cost_one_per_piece() {
        let (session, n) = ("0f42", 3);
        let mut ours = Writes(0, vec![]);
        write_line(&mut ours, &record_line(0, Level::Info, "chat", format_args!("session={session} picked {n} files")));
        assert_eq!(ours.0, 1);
        // What `eprintln!` does: `write_fmt` on the unbuffered stream, then the newline.
        let mut theirs = Writes(0, vec![]);
        let _ = theirs.write_fmt(format_args!("[chat] session={session} picked {n} files\n"));
        assert!(theirs.0 > ours.0, "eprintln! made {} writes", theirs.0);
    }

    #[test]
    fn a_scheduler_error_is_a_record_of_its_own_with_its_level_and_area() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ppm.log");
        let id = 39;
        let mut text = record_line(1_765_250_431_000, Level::Info, "mem", format_args!("Memory watchdog RSS 612 MB"));
        text.push_str(&record_line(1_765_250_432_000, Level::Error, "scheduler", format_args!("Scheduler start failed: {}", "database is locked")));
        text.push_str(&record_line(1_765_250_433_000, Level::Warn, "scheduler", format_args!("Schedule {id} could not start a run: {}", "busy")));
        std::fs::write(&path, text).unwrap();
        let ix = index_for(&path, Format::Ppm).expect("indexed");
        assert_eq!(ix.recs.len(), 3, "not folded into the record above");
        let r = &ix.recs[1];
        assert_eq!((r.tag.as_str(), r.lv, SOURCES[r.src as usize]), ("scheduler", LV_ERROR, "auto"));
        assert_eq!(r.ts, 1_765_250_432_000.0);
    }
}
