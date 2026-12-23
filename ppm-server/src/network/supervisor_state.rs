use serde_json::{json, Map, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
};

static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);
static STATUS_LOCK: Mutex<()> = Mutex::new(());

pub fn status_file(home: &Path) -> PathBuf {
    home.join("status.json")
}

pub fn cmd_file(home: &Path) -> PathBuf {
    home.join(".supervisor-cmd")
}

pub fn read_status(home: &Path) -> Value {
    let path = status_file(home);
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .filter(|v: &Value| v.is_object())
        .unwrap_or_else(|| json!({}))
}

pub fn atomic_write_json(path: &Path, data: &Value) -> std::io::Result<()> {
    let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(
        "{}.tmp.{}.{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        std::process::id(),
        seq,
    ));
    if let Err(e) = fs::write(&tmp, data.to_string()) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Serialized read-modify-write of `status.json` (only if it already exists) so concurrent
/// writers within this process never clobber each other's fields or collide on temp paths.
pub fn update_status_if_exists(
    home: &Path,
    mutate: impl FnOnce(&mut Map<String, Value>),
) -> std::io::Result<()> {
    let _guard = STATUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = status_file(home);
    if !path.exists() {
        return Ok(());
    }
    let mut data = read_status(home);
    if let Some(obj) = data.as_object_mut() {
        mutate(obj);
        atomic_write_json(&path, &data)?;
    }
    Ok(())
}

const LIFECYCLE_ACTIONS: &[&str] = &["resume", "soft_stop", "restart", "upgrade"];
const RELOAD_ACTIONS: &[&str] = &["retunnel", "reshare"];

pub fn write_cmd(home: &Path, action: &str) -> bool {
    let _guard = STATUS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = cmd_file(home);
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(existing) = serde_json::from_str::<Value>(&raw) {
            if let Some(prev) = existing.get("action").and_then(|v| v.as_str()) {
                if !prev.is_empty() && prev != action {
                    let lifecycle_overrides_reload =
                        LIFECYCLE_ACTIONS.contains(&action) && RELOAD_ACTIONS.contains(&prev);
                    if !lifecycle_overrides_reload {
                        return false;
                    }
                }
            }
        }
    }
    atomic_write_json(&path, &json!({ "action": action })).is_ok()
}

/// Strictly parse a JSON value as a positive OS PID (`1..=i32::MAX`).
/// Rejects `<= 0`, values `> i32::MAX` (which would narrow to negative PIDs / `-1`!), floats, and non-numbers.
pub fn parse_positive_pid(val: &Value) -> Option<crate::platform::ProcessId> {
    val.as_i64().and_then(crate::platform::ProcessId::from_i64)
}

pub fn pid_alive(pid: crate::platform::ProcessId) -> bool {
    crate::platform::pid_exists(pid)
}

pub fn value_pid_alive(val: Option<&Value>) -> bool {
    val.and_then(parse_positive_pid).is_some_and(pid_alive)
}

fn send_sigusr2(pid: crate::platform::ProcessId) {
    #[cfg(unix)]
    {
        let _ = crate::platform::signal_usr2(pid);
    }
    #[cfg(not(unix))]
    {
        // On Windows, the supervisor polls `.supervisor-cmd` written by `write_cmd`.
        let _ = pid;
    }
}

pub fn request_tunnel_reload(home: &Path) -> &'static str {
    let status = read_status(home);
    let Some(pid) = status.get("supervisorPid").and_then(parse_positive_pid) else {
        return "no-supervisor";
    };
    if !pid_alive(pid) {
        return "no-supervisor";
    }
    if !write_cmd(home, "retunnel") {
        return "busy";
    }
    send_sigusr2(pid);
    "sent"
}

/// Asks the supervisor to restart the server, as `ppm restart` does (`"sent"`, `"busy"` when another command waits,
/// `"no-supervisor"` for a server started by hand).
pub fn request_server_restart(home: &Path) -> &'static str {
    let status = read_status(home);
    let Some(pid) = status.get("supervisorPid").and_then(parse_positive_pid) else {
        return "no-supervisor";
    };
    if !pid_alive(pid) {
        return "no-supervisor";
    }
    if !write_cmd(home, "restart") {
        return "busy";
    }
    send_sigusr2(pid);
    "sent"
}

pub fn request_share_host_reload(home: &Path) -> &'static str {
    let status = read_status(home);
    let Some(pid) = status.get("supervisorPid").and_then(parse_positive_pid) else {
        return "no-supervisor";
    };
    if !pid_alive(pid) {
        return "no-supervisor";
    }
    let has_cap = status
        .get("capabilities")
        .and_then(|v| v.as_array())
        .is_some_and(|arr| arr.iter().any(|x| x.as_str() == Some("reshare")));
    if !has_cap {
        return "outdated";
    }
    if !write_cmd(home, "reshare") {
        return "busy";
    }
    send_sigusr2(pid);
    "sent"
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn parse_positive_pid_rejects_out_of_range_and_non_positive() {
        assert!(parse_positive_pid(&json!(0)).is_none());
        assert!(parse_positive_pid(&json!(-1)).is_none());
        assert!(parse_positive_pid(&json!(-42)).is_none());
        assert!(parse_positive_pid(&json!((i32::MAX as u64) + 1)).is_none());
        assert!(parse_positive_pid(&json!(u32::MAX)).is_none());
        assert!(parse_positive_pid(&json!(u64::MAX)).is_none());
        assert!(parse_positive_pid(&json!(1.5)).is_none());
        assert!(parse_positive_pid(&json!("1234")).is_none());
        assert!(parse_positive_pid(&json!(null)).is_none());
        assert!(parse_positive_pid(&json!(true)).is_none());

        assert_eq!(parse_positive_pid(&json!(1)).map(|p| p.as_raw_nonzero().get()), Some(1));
        assert_eq!(
            parse_positive_pid(&json!(i32::MAX)).map(|p| p.as_raw_nonzero().get()),
            Some(i32::MAX)
        );
    }

    #[test]
    fn concurrent_update_status_preserves_all_fields() {
        let dir = std::env::temp_dir().join(format!("ppm-status-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(status_file(&dir), r#"{"base":true}"#).unwrap();

        let dir = Arc::new(dir);
        let mut handles = Vec::new();
        for i in 0..16 {
            let d = dir.clone();
            handles.push(std::thread::spawn(move || {
                update_status_if_exists(&d, |obj| {
                    obj.insert(format!("k{i}"), json!(i));
                })
                .unwrap();
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let final_status = read_status(&dir);
        assert_eq!(final_status["base"], json!(true));
        for i in 0..16 {
            assert_eq!(final_status[format!("k{i}")], json!(i));
        }
        let _ = fs::remove_dir_all(&*dir);
    }
}
