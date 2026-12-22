use serde_json::{json, Map, Value};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        LazyLock, Mutex,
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

/// The pid of the server that runs the share host itself (`share_host_serve`).
pub const SHARE_HOST_OWNER: &str = "shareHostOwnerPid";
/// Why this server does not run the share host although it would be its job.
pub const SHARE_HOST_BLOCKED: &str = "shareHostBlocked";
const SHARE_HOST_PREFIX: &str = "shareHost";

/// The `shareHost*` fields of a server that runs without a supervisor, by data folder. They stay in memory: a
/// `status.json` means "a supervisor runs here" to `ppm status`, the watchdog, an upgrade and the backup.
static SERVER_SHARE_HOST: LazyLock<Mutex<HashMap<PathBuf, Map<String, Value>>>> = LazyLock::new(Mutex::default);

/// Publishes this server's own share host fields, seen by `read_status` in this process only. Any other field is
/// dropped: `supervisorPid` or `capabilities` here would announce a supervisor that does not exist.
pub fn publish_server_share_host(home: &Path, pairs: &[(&str, Value)]) {
    let mut all = SERVER_SHARE_HOST.lock().unwrap_or_else(|e| e.into_inner());
    let mine = all.entry(home.to_path_buf()).or_default();
    for (key, value) in pairs.iter().filter(|(k, _)| k.starts_with(SHARE_HOST_PREFIX)) {
        mine.insert((*key).to_owned(), value.clone());
    }
}

/// What the supervisor wrote, with this server's own share host fields in place of the file's.
pub fn read_status(home: &Path) -> Value {
    let mut status = read_status_file(home);
    let all = SERVER_SHARE_HOST.lock().unwrap_or_else(|e| e.into_inner());
    if let (Some(mine), Some(obj)) = (all.get(home), status.as_object_mut()) {
        obj.retain(|k, _| !k.starts_with(SHARE_HOST_PREFIX));
        obj.extend(mine.clone());
    }
    status
}

/// `status.json` as it is on disk: what anything that writes it back, or signals the supervisor, must read.
fn read_status_file(home: &Path) -> Value {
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
    let mut data = read_status_file(home);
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
    let status = read_status_file(home);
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
    let status = read_status_file(home);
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
    fn a_servers_own_share_host_fields_stay_in_memory_and_in_their_folder() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        // What a supervisor that no longer runs left on disk.
        fs::write(status_file(a.path()), r#"{"state":"stopped","shareHostPid":77,"shareHostUrl":"https://old.test"}"#).unwrap();
        publish_server_share_host(
            a.path(),
            &[
                (SHARE_HOST_OWNER, json!(1234)),
                ("shareHostPid", json!(88)),
                ("supervisorPid", json!(1234)),
                ("capabilities", json!(["reshare"])),
            ],
        );
        assert_eq!(read_status(a.path()), json!({"state": "stopped", "shareHostOwnerPid": 1234, "shareHostPid": 88}));
        assert_eq!(read_status(b.path()), json!({}));
        assert!(!status_file(b.path()).exists());

        update_status_if_exists(a.path(), |o| {
            o.insert("serverVersion".into(), json!("9"));
        })
        .unwrap();
        let on_disk: Value = serde_json::from_str(&fs::read_to_string(status_file(a.path())).unwrap()).unwrap();
        assert_eq!(on_disk["shareHostPid"], 77);
        assert!(on_disk.get(SHARE_HOST_OWNER).is_none());
        assert_eq!(request_share_host_reload(a.path()), "no-supervisor");

        publish_server_share_host(b.path(), &[("shareHostPid", json!(5))]);
        assert!(!status_file(b.path()).exists());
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
