//! What `ppm status` reports about the daemon, read the way TS 0.27 reads it
//! (`src/cli/commands/status.ts:getDaemonStatus`): `status.json`, else `ppm.pid`, else nothing.
//!
//! Three things the old Rust reading got wrong for a script that parses `--json`:
//! - the key order: `{ running, minimalMode, … }` from `status.json` but `{ minimalMode, running, … }`
//!   from `ppm.pid` or when nothing runs (the TS object literals differ);
//! - `pid`, `port` and `host` are copied from `status.json` as they are, so a file that lacks one
//!   leaves the key out (`JSON.stringify` drops `undefined`), while the other fields are `null`;
//! - an unreadable `status.json` is "not running" and `ppm.pid` is not consulted.
//!
//! One deliberate difference (T13): a server started with `__serve__` and no supervisor writes no
//! `status.json`, only `server-endpoint.<db>.<pid>.json`. When the files above show nothing
//! running, a live endpoint file of this database counts as running, with `supervisorPid` null.

use serde_json::{Map, Value};
use std::{fs, path::Path};

pub(super) struct Daemon {
    pub running: bool,
    pub minimal_mode: bool,
    pub pid: Option<u32>,
    pub port: Option<u16>,
    pub share_url: Option<String>,
    pub tunnel_pid: Option<u32>,
    pub tunnel_alive: bool,
    pub supervisor_pid: Option<u32>,
    pub supervisor_alive: bool,
    pub state: Option<String>,
    pub paused_at: Option<String>,
    pub pause_reason: Option<String>,
    pub last_crash_error: Option<String>,
    /// Found through its endpoint file, not through `status.json`.
    pub no_supervisor: bool,
    /// `Some(raw)` when the key is present in the JSON, `None` when `JSON.stringify` would drop it.
    raw_pid: Option<Value>,
    raw_port: Option<Value>,
    raw_host: Option<Value>,
    raw: Map<String, Value>,
    running_first: bool,
}

fn pid_of(v: Option<&Value>) -> Option<u32> {
    v.and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()).filter(|p| *p > 0)
}

fn text_of(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str).map(str::to_owned)
}

/// `x ?? null`.
fn or_null(v: Option<&Value>) -> Value {
    v.cloned().unwrap_or(Value::Null)
}

/// JavaScript's `parseInt(text, 10)`: the leading digits, `None` for NaN.
fn parse_int_prefix(text: &str) -> Option<u32> {
    let t = text.trim_start();
    let digits: String = t.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

impl Daemon {
    fn dead() -> Daemon {
        Daemon {
            running: false,
            minimal_mode: false,
            pid: None,
            port: None,
            share_url: None,
            tunnel_pid: None,
            tunnel_alive: false,
            supervisor_pid: None,
            supervisor_alive: false,
            state: None,
            paused_at: None,
            pause_reason: None,
            last_crash_error: None,
            no_supervisor: false,
            raw_pid: Some(Value::Null),
            raw_port: Some(Value::Null),
            raw_host: Some(Value::Null),
            raw: Map::new(),
            running_first: false,
        }
    }

    fn from_status_json(data: &Value, alive: &dyn Fn(u32) -> bool) -> Daemon {
        let pid = pid_of(data.get("pid"));
        let tunnel_pid = pid_of(data.get("tunnelPid"));
        let supervisor_pid = pid_of(data.get("supervisorPid"));
        let mut raw = Map::new();
        for key in ["shareUrl", "state", "pausedAt", "pauseReason", "lastCrashError"] {
            raw.insert(key.to_owned(), or_null(data.get(key)));
        }
        raw.insert("tunnelPid".to_owned(), or_null(data.get("tunnelPid")));
        raw.insert("supervisorPid".to_owned(), or_null(data.get("supervisorPid")));
        Daemon {
            running: pid.is_some_and(alive),
            minimal_mode: data.get("minimalMode") == Some(&Value::Bool(true)),
            pid,
            port: data.get("port").and_then(Value::as_u64).and_then(|n| u16::try_from(n).ok()),
            share_url: text_of(data.get("shareUrl")),
            tunnel_pid,
            tunnel_alive: tunnel_pid.is_some_and(alive),
            supervisor_pid,
            supervisor_alive: supervisor_pid.is_some_and(alive),
            state: text_of(data.get("state")),
            paused_at: text_of(data.get("pausedAt")),
            pause_reason: text_of(data.get("pauseReason")),
            last_crash_error: text_of(data.get("lastCrashError")),
            no_supervisor: false,
            raw_pid: data.get("pid").cloned(),
            raw_port: data.get("port").cloned(),
            raw_host: data.get("host").cloned(),
            raw,
            running_first: true,
        }
    }

    /// The object `ppm status --json` prints (before `healthy`), keys in the order TS writes them.
    pub fn to_json(&self) -> Map<String, Value> {
        let mut out = Map::new();
        let running = Value::Bool(self.running);
        let minimal = Value::Bool(self.minimal_mode);
        if self.running_first {
            out.insert("running".into(), running);
            out.insert("minimalMode".into(), minimal);
        } else {
            out.insert("minimalMode".into(), minimal);
            out.insert("running".into(), running);
        }
        for (key, value) in [("pid", &self.raw_pid), ("port", &self.raw_port), ("host", &self.raw_host)] {
            if let Some(v) = value {
                out.insert(key.into(), v.clone());
            }
        }
        let null = Value::Null;
        let field = |k: &str| self.raw.get(k).unwrap_or(&null).clone();
        out.insert("shareUrl".into(), field("shareUrl"));
        out.insert("tunnelPid".into(), field("tunnelPid"));
        out.insert("tunnelAlive".into(), Value::Bool(self.tunnel_alive));
        out.insert("supervisorPid".into(), field("supervisorPid"));
        out.insert("supervisorAlive".into(), Value::Bool(self.supervisor_alive));
        for key in ["state", "pausedAt", "pauseReason", "lastCrashError"] {
            out.insert(key.into(), field(key));
        }
        out
    }
}

/// `endpoint` answers the live server of this database that no `status.json` names, as
/// `(pid, port)`; it is asked only when nothing else shows a running server.
pub(super) fn read_daemon(
    home: &Path,
    alive: &dyn Fn(u32) -> bool,
    endpoint: &dyn Fn() -> Option<(u32, u16)>,
) -> Daemon {
    let status_file = home.join("status.json");
    let mut daemon = if status_file.exists() {
        match fs::read_to_string(&status_file).ok().and_then(|raw| serde_json::from_str::<Value>(&raw).ok()) {
            Some(data) if data.is_object() => Daemon::from_status_json(&data, alive),
            _ => Daemon::dead(),
        }
    } else if let Ok(raw) = fs::read_to_string(home.join("ppm.pid")) {
        let pid = parse_int_prefix(raw.trim());
        let mut d = Daemon::dead();
        d.running = pid.is_some_and(alive);
        d.pid = pid;
        d.raw_pid = Some(pid.map_or(Value::Null, Value::from));
        d
    } else {
        Daemon::dead()
    };
    if !daemon.running {
        if let Some((pid, port)) = endpoint() {
            daemon.running = true;
            daemon.pid = Some(pid);
            daemon.raw_pid = Some(Value::from(pid));
            daemon.port = Some(port);
            daemon.raw_port = Some(Value::from(port));
            daemon.no_supervisor = daemon.supervisor_pid.is_none();
        }
    }
    daemon
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home_with(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, body) in files {
            fs::write(dir.path().join(name), body).unwrap();
        }
        dir
    }

    fn keys(d: &Daemon) -> Vec<String> {
        d.to_json().keys().cloned().collect()
    }

    const AFTER_PORT_HOST: [&str; 9] = [
        "shareUrl", "tunnelPid", "tunnelAlive", "supervisorPid", "supervisorAlive", "state", "pausedAt",
        "pauseReason", "lastCrashError",
    ];

    fn tail(d: &Daemon) -> Vec<String> {
        let k = keys(d);
        let at = k.iter().position(|x| x == "shareUrl").unwrap();
        k[at..].to_vec()
    }

    #[test]
    fn status_json_puts_running_first_and_drops_absent_pid_port_host() {
        let home = home_with(&[("status.json", r#"{"pid":42,"supervisorPid":41,"state":"running"}"#)]);
        let d = read_daemon(home.path(), &|p| p == 42, &|| None);
        assert!(d.running && !d.supervisor_alive);
        assert_eq!(&keys(&d)[..3], ["running", "minimalMode", "pid"]);
        // port and host are absent from the file, so TS leaves them out; the others are null.
        assert!(!keys(&d).contains(&"port".to_owned()) && !keys(&d).contains(&"host".to_owned()));
        assert_eq!(tail(&d), AFTER_PORT_HOST);
        let j = d.to_json();
        assert_eq!(j["shareUrl"], Value::Null);
        assert_eq!(j["supervisorPid"], 41);
        assert_eq!(j["state"], "running");
    }

    #[test]
    fn status_json_keeps_present_port_host_in_place() {
        let home = home_with(&[("status.json", r#"{"pid":42,"port":3210,"host":"0.0.0.0","minimalMode":true}"#)]);
        let d = read_daemon(home.path(), &|_| true, &|| None);
        assert_eq!(keys(&d)[..5], ["running", "minimalMode", "pid", "port", "host"]);
        assert!(d.minimal_mode);
    }

    #[test]
    fn pid_file_and_nothing_put_minimal_mode_first_with_null_pid_port_host() {
        let home = home_with(&[("ppm.pid", "77\n")]);
        let d = read_daemon(home.path(), &|p| p == 77, &|| None);
        assert!(d.running);
        assert_eq!(keys(&d)[..5], ["minimalMode", "running", "pid", "port", "host"]);
        assert_eq!(d.to_json()["pid"], 77);
        assert_eq!(d.to_json()["port"], Value::Null);

        let none = read_daemon(home_with(&[]).path(), &|_| true, &|| None);
        assert!(!none.running);
        assert_eq!(none.to_json()["pid"], Value::Null);
        assert_eq!(keys(&none)[..2], ["minimalMode", "running"]);
    }

    #[test]
    fn unreadable_status_json_is_dead_and_skips_the_pid_file() {
        let home = home_with(&[("status.json", "{oops"), ("ppm.pid", "77")]);
        let d = read_daemon(home.path(), &|_| true, &|| None);
        assert!(!d.running);
    }

    #[test]
    fn a_live_endpoint_file_makes_a_supervisorless_server_running() {
        let home = home_with(&[]);
        let d = read_daemon(home.path(), &|_| false, &|| Some((900, 3210)));
        assert!(d.running && d.no_supervisor);
        let j = d.to_json();
        assert_eq!((j["pid"].clone(), j["port"].clone()), (Value::from(900), Value::from(3210)));
        assert_eq!(j["supervisorPid"], Value::Null);
        assert_eq!(j["running"], true);
    }

    #[test]
    fn an_endpoint_is_not_asked_when_status_json_shows_a_live_server() {
        let home = home_with(&[("status.json", r#"{"pid":42,"supervisorPid":41}"#)]);
        let d = read_daemon(home.path(), &|_| true, &|| panic!("must not be asked"));
        assert!(d.running && !d.no_supervisor);
    }

    #[test]
    fn a_stale_status_json_yields_to_a_live_endpoint() {
        let home = home_with(&[("status.json", r#"{"pid":42,"supervisorPid":41,"port":1}"#)]);
        let d = read_daemon(home.path(), &|_| false, &|| Some((900, 3210)));
        assert!(d.running);
        assert_eq!(d.pid, Some(900));
        assert_eq!(d.to_json()["port"], 3210);
        assert_eq!(d.to_json()["running"], true);
    }

    #[test]
    fn parse_int_prefix_is_parse_int() {
        assert_eq!(parse_int_prefix("123abc"), Some(123));
        assert_eq!(parse_int_prefix("abc"), None);
        assert_eq!(parse_int_prefix(""), None);
    }
}
