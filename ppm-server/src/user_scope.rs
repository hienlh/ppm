//! A child process in a systemd user scope of its own, under `app.slice`: Linux with a user manager that answers. An OOM kill of
//! a process in `ppm-rs.service`'s own cgroup makes systemd stop the whole service (`OOMPolicy=stop`, the default), every chat
//! with it; in a scope of its own only the scope goes. Used for the speech process and the one that finds references.
use std::{ffi::OsString, process::Stdio, time::Duration};

/// Asked once per server; without a user manager a child is spawned as it is (TS always does that).
static AVAILABLE: tokio::sync::OnceCell<bool> = tokio::sync::OnceCell::const_new();

pub(crate) async fn available() -> bool {
    if !cfg!(target_os = "linux") || std::env::var_os("XDG_RUNTIME_DIR").is_none_or(|v| v.is_empty()) {
        return false;
    }
    *AVAILABLE
        .get_or_init(|| async {
            let probe = tokio::process::Command::new("systemd-run")
                .args(["--user", "--scope", "--quiet", "--collect", "--", "true"])
                .env_remove("NOTIFY_SOCKET")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .status();
            let ok = matches!(tokio::time::timeout(Duration::from_secs(5), probe).await, Ok(Ok(st)) if st.success());
            if !ok {
                log_info!("user-scope", "heavy child processes run in the server's own cgroup: systemd-run --user --scope is not available");
            }
            ok
        })
        .await
}

/// `command` run in a transient scope, called `unit` when one is named, with `limits` as its properties. `systemd-run --scope`
/// execs the command in its own process, so the pid, pipes, environment and cwd are the command's.
pub(crate) fn wrap(command: Vec<OsString>, unit: Option<&str>, limits: &[String]) -> Vec<OsString> {
    let mut out: Vec<OsString> = ["systemd-run", "--user", "--scope", "--quiet", "--collect", "--slice=app.slice"].map(OsString::from).into();
    if let Some(unit) = unit {
        out.push(format!("--unit={unit}").into());
    }
    for limit in limits {
        out.extend(["-p".into(), limit.into()]);
    }
    out.push("--".into());
    out.extend(command);
    out
}
