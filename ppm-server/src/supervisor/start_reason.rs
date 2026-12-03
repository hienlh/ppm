//! Supervisor start-reason decisions, `.restart-reason` request file, `.server-stop.<pid>.json`
//! ordered-stop notes, and `previous_supervisor_died`
//! (`b22b8718:src/services/restart-news/{start-reason,supervisor-start-reason,ordered-stop-note,previous-run-death}.ts`).
use crate::assistant::restart_news::{
    clean_detail, StartReason, START_DETAIL_ENV, START_REASON_ENV, START_REASON_KINDS,
    START_REQUESTED_BY_ENV, UPGRADE_FAILED_DETAIL,
};
use crate::network::supervisor_state::{parse_positive_pid, pid_alive};
use serde_json::{json, Map, Value};
use std::{fs, path::{Path, PathBuf}, time::{SystemTime, UNIX_EPOCH}};

pub const RESTART_REQUEST_MAX_AGE_MS: i64 = 5 * 60_000;
const REQUEST_FILE: &str = ".restart-reason";
const STOP_PREFIX: &str = ".server-stop.";
pub const HEALTH_KILL_MARK_TTL_MS: i64 = 60_000;
pub const BOOT_WINDOW_S: f64 = 10.0 * 60.0;

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn is_start_reason_kind(v: &str) -> bool {
    START_REASON_KINDS.contains(&v)
}

pub fn start_reason_env(reason: &StartReason) -> Vec<(&'static str, String)> {
    let mut vars = vec![(START_REASON_ENV, reason.kind.clone())];
    if let Some(detail) = reason.detail.as_deref().and_then(clean_detail) {
        vars.push((START_DETAIL_ENV, detail));
    }
    if let Some(by) = reason.requested_by.as_deref().and_then(clean_detail) {
        vars.push((START_REQUESTED_BY_ENV, by));
    }
    vars
}

#[allow(dead_code)]
pub fn parse_reason_arg(text: Option<&str>) -> StartReason {
    let Some(clean) = text.and_then(clean_detail) else {
        return StartReason { kind: "manual".into(), detail: None, requested_by: None };
    };
    let word = clean.to_ascii_lowercase();
    if is_start_reason_kind(&word) {
        return StartReason { kind: word, detail: None, requested_by: None };
    }
    let mut split = clean.split(|c: char| c == ':' || c.is_whitespace()).filter(|s| !s.is_empty());
    if let (Some(head), Some(_)) = (split.next(), split.next()) {
        let head_lower = head.to_ascii_lowercase();
        if is_start_reason_kind(&head_lower) {
            let rest = clean[head.len()..].trim_start_matches(|c: char| c == ':' || c.is_whitespace());
            let detail = clean_detail(rest);
            return StartReason { kind: head_lower, detail, requested_by: None };
        }
    }
    StartReason { kind: "manual".into(), detail: Some(clean), requested_by: None }
}

fn request_path(ppm_dir: &Path) -> PathBuf {
    ppm_dir.join(REQUEST_FILE)
}

fn write_private_atomic(path: &Path, body: &str) -> std::io::Result<()> {
    let tmp = path.with_file_name(format!(
        "{}.{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        std::process::id(),
    ));
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(body.as_bytes())?;
    }
    #[cfg(not(unix))]
    {
        fs::write(&tmp, body)?;
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Written by CLI / watchdog just before asking the supervisor to restart the server.
#[allow(dead_code)]
pub fn write_restart_request(ppm_dir: &Path, reason: &StartReason, now: i64) -> std::io::Result<()> {
    if !ppm_dir.exists() {
        fs::create_dir_all(ppm_dir)?;
    }
    let mut obj = Map::new();
    obj.insert("kind".into(), json!(reason.kind));
    if let Some(detail) = reason.detail.as_deref().and_then(clean_detail) {
        obj.insert("detail".into(), json!(detail));
    }
    if let Some(by) = reason.requested_by.as_deref().and_then(clean_detail) {
        obj.insert("requestedBy".into(), json!(by));
    }
    obj.insert("at".into(), json!(now));
    write_private_atomic(&request_path(ppm_dir), &Value::Object(obj).to_string())
}

#[allow(dead_code)]
pub fn clear_restart_request(ppm_dir: &Path) {
    let _ = fs::remove_file(request_path(ppm_dir));
}

pub fn drop_stale_restart_request(ppm_dir: &Path, now: i64) {
    let file = request_path(ppm_dir);
    let keep = fs::read_to_string(&file)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(raw.trim_start_matches('\u{feff}')).ok())
        .and_then(|v| v.get("at").and_then(|a| a.as_i64()))
        .is_some_and(|at| now - at <= RESTART_REQUEST_MAX_AGE_MS && at - now <= 60_000);
    if !keep && file.exists() {
        let _ = fs::remove_file(&file);
    }
}

pub fn peek_restart_requester(ppm_dir: &Path, now: i64) -> Option<String> {
    let raw = fs::read_to_string(request_path(ppm_dir)).ok()?;
    let parsed: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}')).ok()?;
    let at = parsed.get("at")?.as_i64()?;
    if now - at > RESTART_REQUEST_MAX_AGE_MS || at - now > 60_000 {
        return None;
    }
    parsed.get("requestedBy").and_then(|v| v.as_str()).and_then(clean_detail)
}

pub fn requester_note(requested_by: Option<&str>) -> String {
    match requested_by.and_then(clean_detail) {
        Some(by) => format!(" (requested by {by})"),
        None => " (no caller recorded: not sent by a ppm command that records one)".into(),
    }
}

pub fn take_restart_request(ppm_dir: &Path, now: i64) -> Option<StartReason> {
    let file = request_path(ppm_dir);
    let raw = fs::read_to_string(&file).ok()?;
    let _ = fs::remove_file(&file);
    let parsed: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}')).ok()?;
    let kind = parsed.get("kind")?.as_str()?;
    if !is_start_reason_kind(kind) {
        return None;
    }
    let at = parsed.get("at")?.as_i64()?;
    if now - at > RESTART_REQUEST_MAX_AGE_MS || at - now > 60_000 {
        return None;
    }
    Some(StartReason {
        kind: kind.to_owned(),
        detail: parsed.get("detail").and_then(|v| v.as_str()).and_then(clean_detail),
        requested_by: parsed.get("requestedBy").and_then(|v| v.as_str()).and_then(clean_detail),
    })
}

// ── Ordered stop note (`ordered-stop-note.ts`) ───────────────────────────────

fn ordered_stop_path(ppm_dir: &Path, pid: u32) -> PathBuf {
    ppm_dir.join(format!("{STOP_PREFIX}{pid}.json"))
}

/// Written by the supervisor right before stopping server `pid`. Never panics.
pub fn write_ordered_stop(ppm_dir: &Path, pid: Option<u32>, why: &str, now: i64) {
    let Some(pid) = pid.filter(|&p| p > 0) else { return };
    let clean_why = clean_detail(why).unwrap_or_else(|| "stopped by the supervisor".into());
    let body = json!({ "pid": pid, "at": now, "why": clean_why }).to_string();
    let _ = write_private_atomic(&ordered_stop_path(ppm_dir, pid), &body);
}

/// Takes back the note for server `pid` when a kill failed and the server kept answering.
pub fn drop_ordered_stop(ppm_dir: &Path, pid: Option<u32>) {
    let Some(pid) = pid.filter(|&p| p > 0) else { return };
    let _ = fs::remove_file(ordered_stop_path(ppm_dir, pid));
}

// ── Supervisor start-reason state table (`supervisor-start-reason.ts`) ───────

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerExit {
    pub exit_code: Option<i32>,
    pub signal: String,
    pub up_for_s: u64,
    pub stopped: bool,
    pub shutting_down: bool,
    pub health_kill: bool,
    pub restart_requested: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ServerExitDecision {
    StayDown,
    RespawnNow(StartReason),
    RespawnAfterBackoff(StartReason),
}

pub fn merge_request(requested: Option<StartReason>, fallback: StartReason) -> StartReason {
    let Some(req) = requested else { return fallback };
    if req.kind == "manual" && req.detail.is_none() && fallback.kind == "manual" {
        return match req.requested_by {
            Some(by) => StartReason { requested_by: Some(by), ..fallback },
            None => fallback,
        };
    }
    req
}

fn requested_or(take: &mut dyn FnMut() -> Option<StartReason>, fallback: StartReason) -> StartReason {
    merge_request(take(), fallback)
}

pub fn decide_server_exit(
    exit: &ServerExit,
    take_request: &mut dyn FnMut() -> Option<StartReason>,
) -> ServerExitDecision {
    if exit.stopped || exit.shutting_down {
        return ServerExitDecision::StayDown;
    }
    if exit.exit_code == Some(42) || exit.exit_code == Some(0) {
        if exit.health_kill {
            return ServerExitDecision::RespawnNow(StartReason {
                kind: "watchdog".into(),
                detail: Some("the server stopped answering health checks and was stopped".into()),
                requested_by: None,
            });
        }
        let fallback = StartReason {
            kind: "manual".into(),
            detail: if exit.restart_requested {
                None
            } else {
                Some("the server asked to be restarted".into())
            },
            requested_by: None,
        };
        return ServerExitDecision::RespawnNow(requested_or(take_request, fallback));
    }
    if exit.restart_requested {
        return ServerExitDecision::RespawnNow(requested_or(
            take_request,
            StartReason { kind: "manual".into(), detail: None, requested_by: None },
        ));
    }
    if exit.health_kill {
        return ServerExitDecision::RespawnAfterBackoff(StartReason {
            kind: "watchdog".into(),
            detail: Some(format!(
                "the server stopped answering health checks and was killed after {}s",
                exit.up_for_s
            )),
            requested_by: None,
        });
    }
    let code_str = match exit.exit_code {
        Some(c) => c.to_string(),
        None => "null".into(),
    };
    ServerExitDecision::RespawnAfterBackoff(StartReason {
        kind: "crash".into(),
        detail: Some(format!(
            "exit {code_str}, signal {}, after {}s",
            exit.signal, exit.up_for_s
        )),
        requested_by: None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HealthKillMark {
    pub pid: u32,
    pub at: i64,
}

pub fn health_kill_applies(mark: Option<HealthKillMark>, exited_pid: Option<u32>) -> bool {
    matches!((mark, exited_pid), (Some(m), Some(pid)) if m.pid == pid)
}

pub fn health_kill_after_answer(mark: Option<HealthKillMark>, now: i64) -> Option<HealthKillMark> {
    mark.filter(|m| now - m.at <= HEALTH_KILL_MARK_TTL_MS)
}

pub fn health_probe_answered(
    mark: Option<HealthKillMark>,
    now: i64,
    mut drop_note: impl FnMut(u32),
) -> Option<HealthKillMark> {
    let next = health_kill_after_answer(mark, now);
    if let (Some(m), None) = (mark, next) {
        drop_note(m.pid);
    }
    next
}

pub fn resume_after_pause_reason(
    last_crash: &StartReason,
    take_request: &mut dyn FnMut() -> Option<StartReason>,
) -> StartReason {
    let desc = last_crash.detail.as_deref().unwrap_or(&last_crash.kind);
    requested_or(
        take_request,
        StartReason {
            kind: "manual".into(),
            detail: Some(format!("resumed after repeated crashes (last: {desc})")),
            requested_by: None,
        },
    )
}

pub fn resume_after_stop_reason(
    take_request: &mut dyn FnMut() -> Option<StartReason>,
) -> StartReason {
    requested_or(
        take_request,
        StartReason {
            kind: "manual".into(),
            detail: Some("resumed after ppm stop".into()),
            requested_by: None,
        },
    )
}

pub fn restart_without_child_reason(
    take_request: &mut dyn FnMut() -> Option<StartReason>,
) -> StartReason {
    requested_or(
        take_request,
        StartReason { kind: "manual".into(), detail: None, requested_by: None },
    )
}

pub fn revive_reason() -> StartReason {
    StartReason {
        kind: "unknown".into(),
        detail: Some("no server process was running, so the supervisor started one".into()),
        requested_by: None,
    }
}

pub fn upgrade_failed_reason() -> StartReason {
    StartReason {
        kind: "upgrade".into(),
        detail: Some(UPGRADE_FAILED_DETAIL.into()),
        requested_by: None,
    }
}

#[allow(dead_code)]
pub fn is_upgrade_failed(r: Option<&StartReason>) -> bool {
    r.is_some_and(|r| r.kind == "upgrade" && r.detail.as_deref() == Some(UPGRADE_FAILED_DETAIL))
}

pub fn initial_start_reason(
    is_upgrade: bool,
    uptime_s: Option<f64>,
    take_request: &mut dyn FnMut() -> Option<StartReason>,
    previous_death: Option<StartReason>,
) -> StartReason {
    if is_upgrade {
        return StartReason { kind: "upgrade".into(), detail: None, requested_by: None };
    }
    let requested = take_request();
    if let Some(death) = previous_death {
        return match requested.and_then(|r| r.requested_by) {
            Some(by) => StartReason { requested_by: Some(by), ..death },
            None => death,
        };
    }
    let started = StartReason {
        kind: "manual".into(),
        detail: Some("PPM was started (ppm start, or its service starting it again)".into()),
        requested_by: None,
    };
    if let Some(req) = requested {
        return merge_request(Some(req), started);
    }
    if let Some(up) = uptime_s {
        if up < BOOT_WINDOW_S {
            return StartReason {
                kind: "boot".into(),
                detail: Some(format!("the machine started {} min earlier", (up / 60.0).round() as i64)),
                requested_by: None,
            };
        }
    }
    started
}

/// Whether `status.json` predates this machine boot. False when either timestamp is unknown.
pub fn status_from_earlier_boot(boot_at: Option<i64>, status_written_at: Option<i64>) -> bool {
    matches!((boot_at, status_written_at), (Some(boot), Some(written)) if written < boot)
}

/// Whether the supervisor recorded in `prev_status` died while its run was live.
pub fn previous_supervisor_died(
    prev_status: &Value,
    boot_at: Option<i64>,
    written_at: Option<i64>,
) -> bool {
    let state = prev_status.get("state").and_then(|v| v.as_str()).unwrap_or("");
    if !matches!(state, "running" | "paused" | "upgrading") {
        return false;
    }
    let Some(pid) = prev_status.get("supervisorPid").and_then(parse_positive_pid) else {
        return false;
    };
    if status_from_earlier_boot(boot_at, written_at) {
        return false;
    }
    if pid.as_raw_nonzero().get() as u32 == std::process::id() {
        return true;
    }
    !pid_alive(pid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::restart_news::take_ordered_stop;

    fn base_exit() -> ServerExit {
        ServerExit {
            exit_code: Some(1),
            signal: "none".into(),
            up_for_s: 30,
            stopped: false,
            shutting_down: false,
            health_kill: false,
            restart_requested: false,
        }
    }

    #[test]
    fn decide_server_exit_matches_ts_table() {
        struct Case {
            exit: ServerExit,
            req: Option<StartReason>,
            want: ServerExitDecision,
            reads: bool,
        }
        let sr = |k: &str, d: Option<&str>| StartReason {
            kind: k.into(),
            detail: d.map(str::to_owned),
            requested_by: None,
        };
        let cases = vec![
            Case {
                exit: ServerExit { stopped: true, exit_code: Some(0), ..base_exit() },
                req: None,
                want: ServerExitDecision::StayDown,
                reads: false,
            },
            Case {
                exit: ServerExit { shutting_down: true, exit_code: Some(1), ..base_exit() },
                req: None,
                want: ServerExitDecision::StayDown,
                reads: false,
            },
            Case {
                exit: ServerExit { exit_code: Some(42), ..base_exit() },
                req: None,
                want: ServerExitDecision::RespawnNow(sr("manual", Some("the server asked to be restarted"))),
                reads: true,
            },
            Case {
                exit: ServerExit { exit_code: Some(0), restart_requested: true, ..base_exit() },
                req: None,
                want: ServerExitDecision::RespawnNow(sr("manual", None)),
                reads: true,
            },
            Case {
                exit: ServerExit { exit_code: Some(0), restart_requested: true, ..base_exit() },
                req: Some(sr("manual", Some("nightly"))),
                want: ServerExitDecision::RespawnNow(sr("manual", Some("nightly"))),
                reads: true,
            },
            Case {
                exit: ServerExit { exit_code: Some(1), restart_requested: true, ..base_exit() },
                req: None,
                want: ServerExitDecision::RespawnNow(sr("manual", None)),
                reads: true,
            },
            Case {
                exit: ServerExit { exit_code: Some(1), restart_requested: true, ..base_exit() },
                req: Some(sr("recycle", Some("RAM 92%"))),
                want: ServerExitDecision::RespawnNow(sr("recycle", Some("RAM 92%"))),
                reads: true,
            },
            Case {
                exit: ServerExit { exit_code: Some(0), health_kill: true, ..base_exit() },
                req: Some(sr("manual", Some("not ours"))),
                want: ServerExitDecision::RespawnNow(sr("watchdog", Some("the server stopped answering health checks and was stopped"))),
                reads: false,
            },
            Case {
                exit: ServerExit { exit_code: None, signal: "SIGKILL".into(), health_kill: true, up_for_s: 900, ..base_exit() },
                req: Some(sr("manual", None)),
                want: ServerExitDecision::RespawnAfterBackoff(sr("watchdog", Some("the server stopped answering health checks and was killed after 900s"))),
                reads: false,
            },
            Case {
                exit: ServerExit { exit_code: Some(3), up_for_s: 12, ..base_exit() },
                req: Some(sr("manual", Some("left over"))),
                want: ServerExitDecision::RespawnAfterBackoff(sr("crash", Some("exit 3, signal none, after 12s"))),
                reads: false,
            },
            Case {
                exit: ServerExit { exit_code: None, signal: "SIGSEGV".into(), up_for_s: 5, ..base_exit() },
                req: None,
                want: ServerExitDecision::RespawnAfterBackoff(sr("crash", Some("exit null, signal SIGSEGV, after 5s"))),
                reads: false,
            },
        ];

        for c in cases {
            let mut calls = 0usize;
            let mut req = c.req;
            let got = decide_server_exit(&c.exit, &mut || {
                calls += 1;
                req.take()
            });
            assert_eq!(got, c.want);
            assert_eq!(calls > 0, c.reads);
        }
    }

    #[test]
    fn health_kill_mark_and_ordered_stop_note_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let mark = Some(HealthKillMark { pid: 4242, at: 1_000 });
        assert!(health_kill_applies(mark, Some(4242)));
        assert!(!health_kill_applies(mark, Some(5151)));
        assert!(!health_kill_applies(None, Some(4242)));

        write_ordered_stop(dir.path(), Some(4242), "the health check found it not answering", 1_000);
        let drop_fn = |pid: u32| drop_ordered_stop(dir.path(), Some(pid));

        assert_eq!(health_probe_answered(mark, 6_000, drop_fn), mark);
        assert!(ordered_stop_path(dir.path(), 4242).exists());

        assert_eq!(health_probe_answered(mark, 1_000 + HEALTH_KILL_MARK_TTL_MS + 1, drop_fn), None);
        assert!(!ordered_stop_path(dir.path(), 4242).exists());
        assert_eq!(take_ordered_stop(dir.path(), 4242, 0, 100_000), None);
    }

    #[test]
    fn initial_start_reason_precedence_matches_ts() {
        let mut calls = 0;
        let r = initial_start_reason(true, Some(60.0), &mut || { calls += 1; None }, None);
        assert_eq!(r.kind, "upgrade");
        assert_eq!(calls, 0);

        let r = initial_start_reason(
            false,
            Some(60.0),
            &mut || Some(StartReason { kind: "watchdog".into(), detail: Some("RAM".into()), requested_by: None }),
            None,
        );
        assert_eq!(r.kind, "watchdog");
        assert_eq!(r.detail.as_deref(), Some("RAM"));

        let r = initial_start_reason(false, Some(120.0), &mut || None, None);
        assert_eq!(r.kind, "boot");
        assert_eq!(r.detail.as_deref(), Some("the machine started 2 min earlier"));

        let r = initial_start_reason(false, Some(BOOT_WINDOW_S + 1.0), &mut || None, None);
        assert_eq!(r.kind, "manual");
        assert_eq!(r.detail.as_deref(), Some("PPM was started (ppm start, or its service starting it again)"));
    }

    #[test]
    fn restart_request_roundtrip_and_expiry() {
        let dir = tempfile::tempdir().unwrap();
        let req = StartReason {
            kind: "manual".into(),
            detail: Some("deploy\nnow".into()),
            requested_by: Some("ppm restart".into()),
        };
        write_restart_request(dir.path(), &req, 10_000).unwrap();
        assert_eq!(peek_restart_requester(dir.path(), 15_000).as_deref(), Some("ppm restart"));
        let taken = take_restart_request(dir.path(), 15_000).unwrap();
        assert_eq!(taken.kind, "manual");
        assert_eq!(taken.detail.as_deref(), Some("deploy now"));
        assert_eq!(taken.requested_by.as_deref(), Some("ppm restart"));
        assert!(take_restart_request(dir.path(), 15_000).is_none());

        // Stale request is dropped
        write_restart_request(dir.path(), &req, 10_000).unwrap();
        drop_stale_restart_request(dir.path(), 10_000 + RESTART_REQUEST_MAX_AGE_MS + 1);
        assert!(!request_path(dir.path()).exists());
    }
}
