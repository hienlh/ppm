//! Per-process server endpoint file publishing and discovery reading
//! (`b22b8718:src/services/server-endpoint-file.ts`).
//!
//! File name: `<ppm_dir>/server-endpoint.<dbFile>.<pid>.json` (mode `0600` on Unix, atomic
//! `.tmp` + rename). Removed cleanly on server exit via [`EndpointGuard`].

use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const PREFIX: &str = "server-endpoint.";
const SUFFIX: &str = ".json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerEndpoint {
    pub pid: u32,
    #[serde(rename = "baseUrl")]
    pub base_url: String,
    #[serde(rename = "instanceId")]
    pub instance_id: String,
    #[serde(rename = "dbFile")]
    pub db_file: String,
    #[serde(default)]
    pub version: String,
    #[serde(rename = "startedAt", default)]
    pub started_at: String,
    #[serde(rename = "helloPort", default, skip_serializing_if = "Option::is_none")]
    pub hello_port: Option<u16>,
}

#[derive(Debug, Clone)]
pub struct EndpointEntry {
    pub endpoint: ServerEndpoint,
    pub file: PathBuf,
    pub alive: bool,
}

pub struct PublishEndpointInfo<'a> {
    pub port: u16,
    pub host: &'a str,
    pub db_file: &'a str,
    pub version: &'a str,
    pub instance_id: &'a str,
    pub hello_port: Option<u16>,
}

/// RAII guard that removes this server's endpoint file when dropped on graceful shutdown.
pub struct EndpointGuard {
    path: Option<PathBuf>,
}

impl EndpointGuard {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
}

impl Drop for EndpointGuard {
    fn drop(&mut self) {
        if let Some(p) = self.path.take() {
            let _ = fs::remove_file(p);
        }
    }
}

pub fn db_basename(db_file: &str) -> &str {
    Path::new(db_file)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(db_file)
}

pub fn endpoint_file_path(db_file: &str, pid: u32, dir: &Path) -> PathBuf {
    let db = db_basename(db_file);
    dir.join(format!("{PREFIX}{db}.{pid}{SUFFIX}"))
}

/// URL a local CLI reaches a server bound to `host`:`port` on (`endpointBaseUrl`).
pub fn endpoint_base_url(port: u16, host: &str) -> String {
    let h = host.trim().to_ascii_lowercase();
    if h.is_empty()
        || h == "0.0.0.0"
        || h == "::"
        || h == "localhost"
        || h == "::ffff:0.0.0.0"
    {
        return format!("http://127.0.0.1:{port}");
    }
    let addr = match h.strip_prefix("::ffff:") {
        Some(rest) if rest.contains('.') => rest,
        _ => h.as_str(),
    };
    if addr.contains(':') && !(addr.starts_with('[') && addr.ends_with(']')) {
        format!("http://[{addr}]:{port}")
    } else {
        format!("http://{addr}:{port}")
    }
}

fn write_owner_only(path: &Path, bytes: &[u8]) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(bytes)?;
        f.flush()?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        fs::write(path, bytes)
    }
}

/// Publish `<dir>/server-endpoint.<dbFile>.<pid>.json` atomically (`0600` on Unix) and prune
/// dead-PID endpoint files for the same database.
pub fn publish_server_endpoint(
    dir: &Path,
    info: &PublishEndpointInfo<'_>,
) -> io::Result<EndpointGuard> {
    publish_server_endpoint_for_pid(dir, std::process::id(), info)
}

pub(crate) fn publish_server_endpoint_for_pid(
    dir: &Path,
    pid: u32,
    info: &PublishEndpointInfo<'_>,
) -> io::Result<EndpointGuard> {
    fs::create_dir_all(dir)?;
    remove_stale_endpoints_except(info.db_file, dir, pid);
    let db = db_basename(info.db_file);
    let file = endpoint_file_path(db, pid, dir);
    let body = ServerEndpoint {
        pid,
        base_url: endpoint_base_url(info.port, info.host),
        instance_id: info.instance_id.to_owned(),
        db_file: db.to_owned(),
        version: info.version.to_owned(),
        started_at: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        hello_port: info.hello_port.filter(|&p| p > 0),
    };
    let bytes = serde_json::to_vec(&body).map_err(io::Error::other)?;
    let tmp = dir.join(format!("{PREFIX}{db}.{pid}{SUFFIX}.tmp"));
    write_owner_only(&tmp, &bytes)?;
    fs::rename(&tmp, &file)?;
    Ok(EndpointGuard { path: Some(file) })
}

fn parse_endpoint(file: &Path) -> Option<ServerEndpoint> {
    let raw = fs::read_to_string(file).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let pid = v.get("pid")?.as_u64().and_then(|n| u32::try_from(n).ok())?;
    let base_url = v.get("baseUrl")?.as_str()?.to_owned();
    let instance_id = v.get("instanceId")?.as_str()?.to_owned();
    let db_file = v.get("dbFile")?.as_str()?.to_owned();
    let version = v
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let started_at = v
        .get("startedAt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let hello_port = v
        .get("helloPort")
        .and_then(Value::as_u64)
        .and_then(|n| (1..=65535).contains(&n).then_some(n as u16));
    Some(ServerEndpoint {
        pid,
        base_url,
        instance_id,
        db_file,
        version,
        started_at,
        hello_port,
    })
}

/// Every endpoint file for `db_file` in `dir`, with whether its PID is currently alive.
pub fn read_server_endpoints(db_file: &str, dir: &Path) -> Vec<EndpointEntry> {
    read_server_endpoints_with(db_file, dir, crate::supervisor::is_pid_running)
}

pub(crate) fn read_server_endpoints_with<F: Fn(u32) -> bool>(
    db_file: &str,
    dir: &Path,
    is_alive: F,
) -> Vec<EndpointEntry> {
    let db = db_basename(db_file);
    let prefix = format!("{PREFIX}{db}.");
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(mid) = name.strip_prefix(&prefix).and_then(|s| s.strip_suffix(SUFFIX)) else {
            continue;
        };
        let Ok(pid) = mid.parse::<u32>() else {
            continue;
        };
        if pid == 0 {
            continue;
        }
        let file = entry.path();
        let Some(endpoint) = parse_endpoint(&file) else {
            continue;
        };
        if endpoint.pid != pid || endpoint.db_file != db {
            continue;
        }
        let alive = is_alive(pid);
        out.push(EndpointEntry {
            endpoint,
            file,
            alive,
        });
    }
    out.sort_by_key(|e| e.endpoint.pid);
    out
}

fn remove_stale_endpoints_except(db_file: &str, dir: &Path, keep_pid: u32) {
    for entry in read_server_endpoints(db_file, dir) {
        if !entry.alive && entry.endpoint.pid != keep_pid {
            let _ = fs::remove_file(&entry.file);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_base_url_normalizes_wildcards_and_ipv6() {
        assert_eq!(endpoint_base_url(8303, "0.0.0.0"), "http://127.0.0.1:8303");
        assert_eq!(endpoint_base_url(8303, "::"), "http://127.0.0.1:8303");
        assert_eq!(endpoint_base_url(8303, "localhost"), "http://127.0.0.1:8303");
        assert_eq!(endpoint_base_url(8303, "::ffff:0.0.0.0"), "http://127.0.0.1:8303");
        assert_eq!(endpoint_base_url(8303, "::ffff:127.0.0.2"), "http://127.0.0.2:8303");
        assert_eq!(endpoint_base_url(8303, "::1"), "http://[::1]:8303");
        assert_eq!(endpoint_base_url(8303, "192.168.1.5"), "http://192.168.1.5:8303");
    }

    #[test]
    fn publish_prunes_dead_enforces_mode_and_unlinks_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let dead_pid = 999_999u32;
        let dead_file = endpoint_file_path("ppm-rs.db", dead_pid, dir.path());
        fs::write(
            &dead_file,
            serde_json::to_vec(&ServerEndpoint {
                pid: dead_pid,
                base_url: "http://127.0.0.1:8301".into(),
                instance_id: "dead-inst".into(),
                db_file: "ppm-rs.db".into(),
                version: "0.26.48".into(),
                started_at: "2026-12-03T00:00:00.000Z".into(),
                hello_port: None,
            })
            .unwrap(),
        )
        .unwrap();

        let guard = publish_server_endpoint(
            dir.path(),
            &PublishEndpointInfo {
                port: 8303,
                host: "127.0.0.1",
                db_file: "ppm-rs.db",
                version: "0.26.48",
                instance_id: "live-inst",
                hello_port: Some(45123),
            },
        )
        .unwrap();

        assert!(!dead_file.exists(), "dead PID endpoint file must be pruned");
        let path = guard.path().unwrap().to_path_buf();
        assert!(path.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let entries = read_server_endpoints("ppm-rs.db", dir.path());
        assert_eq!(entries.len(), 1);
        assert!(entries[0].alive);
        assert_eq!(entries[0].endpoint.instance_id, "live-inst");
        assert_eq!(entries[0].endpoint.hello_port, Some(45123));

        // Mismatched pid or dbFile inside JSON is ignored.
        let bogus = endpoint_file_path("ppm-rs.db", 12345, dir.path());
        fs::write(
            &bogus,
            r#"{"pid":99999,"baseUrl":"http://127.0.0.1:9999","instanceId":"x","dbFile":"ppm-rs.db"}"#,
        )
        .unwrap();
        assert_eq!(read_server_endpoints("ppm-rs.db", dir.path()).len(), 1);

        drop(guard);
        assert!(!path.exists(), "Drop must remove published endpoint file");
    }
}
