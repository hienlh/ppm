//! Supervisor state machine, atomic `status.json`, lockfile, and `.supervisor-cmd` IPC
//! (`b22b8718:src/services/supervisor-state.ts`).
use crate::network::supervisor_state::{atomic_write_json, parse_positive_pid, pid_alive};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::UNIX_EPOCH,
};

static STATUS_WRITE_LOCK: Mutex<()> = Mutex::new(());
static CLAIM_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn cmd_file(home: &Path) -> PathBuf {
    home.join(".supervisor-cmd")
}

pub fn status_file(home: &Path) -> PathBuf {
    home.join("status.json")
}

pub fn pid_file(home: &Path) -> PathBuf {
    home.join("ppm.pid")
}

pub fn lock_file(home: &Path) -> PathBuf {
    home.join(".start-lock")
}

pub fn restarting_flag(home: &Path) -> PathBuf {
    home.join(".restarting")
}

pub fn server_shutdown_file(home: &Path) -> PathBuf {
    home.join(".server-shutdown")
}

pub fn server_port_file(home: &Path) -> PathBuf {
    home.join(".server-port")
}

pub fn log_file(home: &Path) -> PathBuf {
    home.join("ppm.log")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SupervisorState {
    Running,
    Paused,
    Stopped,
    Upgrading,
}

impl SupervisorState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Stopped => "stopped",
            Self::Upgrading => "upgrading",
        }
    }
}

/// When `status.json` was last written (epoch ms), or `None` when absent/unreadable.
pub fn status_written_at(home: &Path) -> Option<i64> {
    let modified = fs::metadata(status_file(home)).ok()?.modified().ok()?;
    let dur = modified.duration_since(UNIX_EPOCH).ok()?;
    Some(dur.as_millis() as i64)
}

pub fn read_status(home: &Path) -> Value {
    let path = status_file(home);
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(s.trim_start_matches('\u{feff}')).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| json!({}))
}

/// Full atomic rewrite of `status.json` (use at supervisor startup to clear stale fields).
pub fn write_status(home: &Path, data: &Value) -> std::io::Result<()> {
    let _guard = STATUS_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    atomic_write_json(&status_file(home), data)
}

/// Atomic read-modify-write patch of `status.json` (creates the file if absent).
pub fn update_status(home: &Path, patch: &Map<String, Value>) -> std::io::Result<()> {
    let _guard = STATUS_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut data = read_status(home);
    let Some(obj) = data.as_object_mut() else {
        return Ok(());
    };
    for (k, v) in patch {
        obj.insert(k.clone(), v.clone());
    }
    atomic_write_json(&status_file(home), &data)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CmdAction {
    SoftStop,
    Resume,
    Restart,
    Retunnel,
    Reshare,
    Upgrade,
}

impl CmdAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SoftStop => "soft_stop",
            Self::Resume => "resume",
            Self::Restart => "restart",
            Self::Retunnel => "retunnel",
            Self::Reshare => "reshare",
            Self::Upgrade => "upgrade",
        }
    }

    pub fn is_lifecycle(self) -> bool {
        matches!(self, Self::Resume | Self::SoftStop | Self::Restart | Self::Upgrade)
    }

    pub fn is_reload(self) -> bool {
        matches!(self, Self::Retunnel | Self::Reshare)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SupervisorCmd {
    pub action: CmdAction,
    pub requested_by: Option<String>,
}

/// Atomically claim and read `.supervisor-cmd` by renaming to a private claimed file,
/// reading its JSON payload, and unlinking the claimed file.
pub fn read_and_delete_cmd(home: &Path) -> Option<SupervisorCmd> {
    let seq = CLAIM_SEQ.fetch_add(1, Ordering::Relaxed);
    let src = cmd_file(home);
    let claimed = home.join(format!(".supervisor-cmd.claimed.{}.{}", std::process::id(), seq));
    if fs::rename(&src, &claimed).is_err() {
        return None;
    }
    let raw = fs::read_to_string(&claimed).ok();
    let _ = fs::remove_file(&claimed);
    let raw = raw?;
    let parsed: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}')).ok()?;
    let action: CmdAction = serde_json::from_value(parsed.get("action")?.clone()).ok()?;
    let requested_by = parsed
        .get("requestedBy")
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    Some(SupervisorCmd { action, requested_by })
}

/// Write `.supervisor-cmd` without clobbering a different unclaimed command, except that
/// lifecycle actions (`resume`/`soft_stop`/`restart`/`upgrade`) override reload actions
/// (`retunnel`/`reshare`).
#[allow(dead_code)]
pub fn write_cmd(home: &Path, action: CmdAction, requested_by: Option<&str>) -> bool {
    let _guard = STATUS_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = cmd_file(home);
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(existing) = serde_json::from_str::<Value>(raw.trim_start_matches('\u{feff}')) {
            if let Some(prev) = existing
                .get("action")
                .and_then(|v| serde_json::from_value::<CmdAction>(v.clone()).ok())
            {
                if prev != action {
                    let lifecycle_overrides_reload = action.is_lifecycle() && prev.is_reload();
                    if !lifecycle_overrides_reload {
                        return false;
                    }
                }
            }
        }
    }
    let mut payload = Map::new();
    payload.insert("action".into(), json!(action.as_str()));
    if let Some(by) = requested_by {
        payload.insert("requestedBy".into(), json!(by));
    }
    atomic_write_json(&path, &Value::Object(payload)).is_ok()
}

/// Exclusive lockfile `.start-lock` preventing concurrent `ppm start` races.
/// Reclaims a stale lock if the recorded PID is dead or unparseable.
#[allow(dead_code)]
pub fn acquire_lock(home: &Path) -> bool {
    let path = lock_file(home);
    let pid_str = std::process::id().to_string();
    match OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(mut f) => f.write_all(pid_str.as_bytes()).is_ok(),
        Err(_) => {
            let existing = match fs::read_to_string(&path) {
                Ok(s) => s,
                Err(_) => return false,
            };
            if let Ok(raw_pid) = existing.trim().parse::<i64>() {
                if let Some(pid) = parse_positive_pid(&json!(raw_pid)) {
                    if pid_alive(pid) {
                        return false;
                    }
                }
            }
            fs::write(&path, pid_str.as_bytes()).is_ok()
        }
    }
}

#[allow(dead_code)]
pub fn release_lock(home: &Path) {
    let _ = fs::remove_file(lock_file(home));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_and_read_cmd_respects_lifecycle_over_reload_priority() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_and_delete_cmd(dir.path()).is_none());

        assert!(write_cmd(dir.path(), CmdAction::Retunnel, None));
        // Second reload does not clobber first reload
        assert!(!write_cmd(dir.path(), CmdAction::Reshare, None));
        // Same action is idempotent
        assert!(write_cmd(dir.path(), CmdAction::Retunnel, None));
        // Lifecycle action overrides pending reload
        assert!(write_cmd(dir.path(), CmdAction::Resume, Some("cli-test")));
        // Reload yields to pending lifecycle action
        assert!(!write_cmd(dir.path(), CmdAction::Retunnel, None));
        // Different lifecycle action yields to pending lifecycle action
        assert!(!write_cmd(dir.path(), CmdAction::SoftStop, None));

        let claimed = read_and_delete_cmd(dir.path()).expect("claimed command");
        assert_eq!(claimed.action, CmdAction::Resume);
        assert_eq!(claimed.requested_by.as_deref(), Some("cli-test"));
        assert!(read_and_delete_cmd(dir.path()).is_none());
    }

    #[test]
    fn status_write_update_and_mtime_work_atomically() {
        let dir = tempfile::tempdir().unwrap();
        assert!(status_written_at(dir.path()).is_none());

        write_status(dir.path(), &json!({"supervisorPid": 123, "state": "running"})).unwrap();
        assert!(status_written_at(dir.path()).is_some());

        let mut patch = Map::new();
        patch.insert("pid".into(), json!(456));
        patch.insert("serverPort".into(), json!(41234));
        update_status(dir.path(), &patch).unwrap();

        let st = read_status(dir.path());
        assert_eq!(st["supervisorPid"], json!(123));
        assert_eq!(st["state"], json!("running"));
        assert_eq!(st["pid"], json!(456));
        assert_eq!(st["serverPort"], json!(41234));
    }

    #[test]
    fn start_lock_blocks_live_holder_and_reclaims_stale_pid() {
        let dir = tempfile::tempdir().unwrap();
        assert!(acquire_lock(dir.path()));
        // Current process holds the lock, so a second acquire refuses
        assert!(!acquire_lock(dir.path()));
        release_lock(dir.path());
        assert!(!lock_file(dir.path()).exists());

        // Stale lock with a dead PID is reclaimed
        fs::write(lock_file(dir.path()), "2147483000").unwrap();
        assert!(acquire_lock(dir.path()));
        assert_eq!(
            fs::read_to_string(lock_file(dir.path())).unwrap(),
            std::process::id().to_string()
        );
        release_lock(dir.path());
    }
}
