use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};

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
    let tmp = path.with_file_name(format!(
        "{}.tmp.{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        std::process::id()
    ));
    fs::write(&tmp, data.to_string())?;
    fs::rename(&tmp, path)
}

const LIFECYCLE_ACTIONS: &[&str] = &["resume", "soft_stop", "restart", "upgrade"];
const RELOAD_ACTIONS: &[&str] = &["retunnel", "reshare"];

pub fn write_cmd(home: &Path, action: &str) -> bool {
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
    fs::write(&path, json!({ "action": action }).to_string()).is_ok()
}

fn pid_alive(pid: u32) -> bool {
    let Some(raw) = rustix::process::Pid::from_raw(pid as i32) else {
        return false;
    };
    rustix::process::test_kill_process(raw).is_ok()
}

fn send_sigusr2(pid: u32) {
    if let Some(raw) = rustix::process::Pid::from_raw(pid as i32) {
        let _ = rustix::process::kill_process(raw, rustix::process::Signal::USR2);
    }
}

pub fn request_tunnel_reload(home: &Path) -> &'static str {
    let status = read_status(home);
    let Some(pid) = status
        .get("supervisorPid")
        .and_then(|v| v.as_u64())
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&p| p > 0)
    else {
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

pub fn request_share_host_reload(home: &Path) -> &'static str {
    let status = read_status(home);
    let Some(pid) = status
        .get("supervisorPid")
        .and_then(|v| v.as_u64())
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&p| p > 0)
    else {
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
