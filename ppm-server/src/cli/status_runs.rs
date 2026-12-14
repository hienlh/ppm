//! `ppm status --runs` (ppm-rs's own, docs/deviations.md): the server's run log, the settings row `server_run_log` the
//! server keeps for restart news (`assistant/restart_news.rs`, its last 20 runs). Each run says when it started, why, and
//! how it ended: a clean stop and what asked for it, still running, or no stop written at all, which is a crash, a kill
//! or a power cut. Read-only: the database is opened read-only and never created or migrated.

use crate::{
    assistant::restart_news::{parse_runs, ServerRun, SERVER_RUN_LOG_ROW},
    cli::{
        client::CliContext,
        slice_c::project_ctx::{fail, open_db_readonly_if_present, table_exists, C_DIM, C_GREEN, C_RED, C_RESET, C_YELLOW},
    },
};
use chrono::TimeZone;
use rusqlite::OptionalExtension;
use serde_json::{json, Value};

pub(super) fn run(ctx: &CliContext, as_json: bool) {
    let runs = read_runs(ctx).unwrap_or_else(|e| fail(&e));
    let ends = endings(&runs, crate::supervisor::is_pid_running);
    if as_json {
        let list: Vec<Value> = runs.iter().zip(&ends).map(|(r, e)| run_json(r, *e)).collect();
        println!("{}", serde_json::to_string_pretty(&json!({ "runs": list })).unwrap_or_default());
    } else {
        print!("{}", runs_text(&runs, &ends));
    }
}

fn read_runs(ctx: &CliContext) -> Result<Vec<ServerRun>, String> {
    let Some(db) = open_db_readonly_if_present(ctx)? else { return Ok(Vec::new()) };
    if !table_exists(&db, "settings")? {
        return Ok(Vec::new());
    }
    let raw: Option<String> = db
        .query_row("SELECT value FROM settings WHERE key = ?1", [SERVER_RUN_LOG_ROW], |r| r.get(0))
        .optional()
        .map_err(|e| format!("Failed to read the server run log: {e}"))?;
    Ok(parse_runs(raw.as_deref()))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Ending {
    Stopped,
    Running,
    /// No stop was written: the process died without shutting down.
    NoCleanStop,
}

/// How each run ended. Only the newest run can still be running, and only while its process lives.
fn endings(runs: &[ServerRun], alive: impl Fn(u32) -> bool) -> Vec<Ending> {
    runs.iter()
        .enumerate()
        .map(|(i, r)| match r.stopped_at {
            Some(_) => Ending::Stopped,
            None if i + 1 == runs.len() && u32::try_from(r.pid).is_ok_and(&alive) => Ending::Running,
            None => Ending::NoCleanStop,
        })
        .collect()
}

fn iso(ms: i64) -> String {
    chrono::Utc.timestamp_millis_opt(ms).single().map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)).unwrap_or_else(|| ms.to_string())
}

fn run_json(r: &ServerRun, end: Ending) -> Value {
    json!({
        "pid": r.pid,
        "version": r.version,
        "build": r.build,
        "startedAt": iso(r.started_at),
        "startReason": r.start_reason,
        "startDetail": r.start_detail,
        "requestedBy": r.requested_by,
        "stoppedAt": r.stopped_at.map(iso),
        "stopTrigger": r.stop_trigger,
        "ended": match end { Ending::Stopped => "stopped", Ending::Running => "running", Ending::NoCleanStop => "no-clean-stop" },
    })
}

fn runs_text(runs: &[ServerRun], ends: &[Ending]) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    if runs.is_empty() {
        let _ = writeln!(out, "{C_DIM}No server runs recorded yet.{C_RESET}");
        return out;
    }
    let _ = writeln!(out, "Server runs ({}), oldest first:", runs.len());
    for (r, end) in runs.iter().zip(ends) {
        let why: Vec<&str> = [r.start_reason.as_deref(), r.start_detail.as_deref()].into_iter().flatten().collect();
        let mut reason = if why.is_empty() { String::new() } else { format!(" ({})", why.join(": ")) };
        if let Some(by) = r.requested_by.as_deref() {
            reason.push_str(&format!(" {C_DIM}requested by {by}{C_RESET}"));
        }
        let build = r.build.as_deref().map(|b| format!(" build {b}")).unwrap_or_default();
        let ended = match end {
            Ending::Stopped => {
                let by = r.stop_trigger.as_deref().map(|t| format!(" ({t})")).unwrap_or_default();
                format!("{C_GREEN}stopped{C_RESET} {}{by}", iso(r.stopped_at.unwrap_or_default()))
            }
            Ending::Running => format!("{C_GREEN}running{C_RESET}"),
            Ending::NoCleanStop => format!("{C_RED}no clean stop{C_RESET} {C_YELLOW}(crash, kill or power loss){C_RESET}"),
        };
        let _ = writeln!(out, "  {} v{}{build} pid {}{reason} → {ended}", iso(r.started_at), r.version, r.pid);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(pid: i64, at: i64, reason: Option<&str>, stopped: Option<(i64, &str)>) -> ServerRun {
        ServerRun {
            pid,
            version: "0.9.1".into(),
            started_at: at,
            start_reason: reason.map(str::to_owned),
            stopped_at: stopped.map(|s| s.0),
            stop_trigger: stopped.map(|s| s.1.to_owned()),
            ..Default::default()
        }
    }

    #[test]
    fn a_run_shows_its_build_why_it_started_and_who_asked() {
        let mut r = run(20, 1_796_000_000_000, Some("upgrade"), None);
        r.build = Some("7d104e6a4".into());
        r.start_detail = Some("install build 7d104e6a4 (task ppm/283)".into());
        r.requested_by = Some("ppm start".into());
        let text = strip_ansi(&runs_text(std::slice::from_ref(&r), &[Ending::Running]));
        assert!(
            text.contains("v0.9.1 build 7d104e6a4 pid 20 (upgrade: install build 7d104e6a4 (task ppm/283)) requested by ppm start → running"),
            "{text}"
        );
        let j = run_json(&r, Ending::Running);
        assert_eq!((j["build"].as_str(), j["startDetail"].as_str(), j["requestedBy"].as_str()), (Some("7d104e6a4"), Some("install build 7d104e6a4 (task ppm/283)"), Some("ppm start")));
    }

    fn strip_ansi(s: &str) -> String {
        regex::Regex::new("\x1b\\[[0-9;]*m").unwrap().replace_all(s, "").into_owned()
    }

    #[test]
    fn each_run_says_how_it_ended() {
        let t = 1_796_000_000_000;
        let runs = vec![
            run(10, t, Some("boot"), Some((t + 60_000, "SIGTERM"))),
            run(11, t + 120_000, None, None),
            run(12, t + 240_000, Some("crash"), None),
        ];
        assert_eq!(endings(&runs, |pid| pid == 12), [Ending::Stopped, Ending::NoCleanStop, Ending::Running]);
        // The newest run whose process is gone died too; an older run is never "running", even if its pid was reused.
        let ends = endings(&runs, |pid| pid == 11);
        assert_eq!(ends, [Ending::Stopped, Ending::NoCleanStop, Ending::NoCleanStop]);
        let text = strip_ansi(&runs_text(&runs, &endings(&runs, |pid| pid == 12)));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "Server runs (3), oldest first:");
        assert_eq!(lines[1], format!("  {} v0.9.1 pid 10 (boot) → stopped {} (SIGTERM)", iso(t), iso(t + 60_000)));
        assert_eq!(lines[2], format!("  {} v0.9.1 pid 11 → no clean stop (crash, kill or power loss)", iso(t + 120_000)));
        assert_eq!(lines[3], format!("  {} v0.9.1 pid 12 (crash) → running", iso(t + 240_000)));
        let j = run_json(&runs[0], Ending::Stopped);
        assert_eq!((j["ended"].as_str(), j["stopTrigger"].as_str(), j["startedAt"].as_str()), (Some("stopped"), Some("SIGTERM"), Some(iso(t).as_str())));
        assert_eq!(strip_ansi(&runs_text(&[], &[])), "No server runs recorded yet.\n");
    }

    #[test]
    fn the_run_log_is_read_from_the_settings_row_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = CliContext { home: dir.path().to_path_buf(), profile: None, db_file: "ppm.db".into(), db_path: dir.path().join("ppm.db"), strict_instance: None };
        assert!(read_runs(&ctx).unwrap().is_empty());
        assert!(!ctx.db_path.exists(), "a missing database is not created");
        let db = rusqlite::Connection::open(&ctx.db_path).unwrap();
        db.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT)").unwrap();
        assert!(read_runs(&ctx).unwrap().is_empty());
        let row = r#"{"version":1,"runs":[{"pid":5,"version":"0.9.0","startedAt":1000,"startReason":"boot","stoppedAt":2000,"stopTrigger":"upgrade"},{"pid":6,"version":"0.9.1","startedAt":3000}]}"#;
        db.execute("INSERT INTO settings(key, value) VALUES(?1, ?2)", [SERVER_RUN_LOG_ROW, row]).unwrap();
        drop(db);
        let runs = read_runs(&ctx).unwrap();
        assert_eq!(runs.iter().map(|r| r.pid).collect::<Vec<_>>(), [5, 6]);
        assert_eq!(runs[0].stop_trigger.as_deref(), Some("upgrade"));
    }
}
