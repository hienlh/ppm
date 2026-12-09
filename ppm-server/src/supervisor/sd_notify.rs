//! Systemd `sd_notify` helper and `NOTIFY_SOCKET` stripping (`b22b8718:src/services/sd-notify.ts`).
//!
//! Only the supervisor (and its self-replace successor) may keep `NOTIFY_SOCKET`. Every other child
//! (server, edge, tunnel) must strip it so a descendant never sends `STOPPING=1` or `MAINPID=` to
//! systemd under `NotifyAccess=all` (hienlh/ppm#38).
use std::process::Command as StdCommand;
use tokio::process::Command as TokioCommand;

pub fn strip_notify_socket_tokio(cmd: &mut TokioCommand) {
    cmd.env_remove("NOTIFY_SOCKET");
}

#[allow(dead_code)]
pub fn strip_notify_socket_std(cmd: &mut StdCommand) {
    cmd.env_remove("NOTIFY_SOCKET");
}

/// What the supervisor tells systemd once it is ready. An autostart unit written by TS 0.27 runs bun on the npm
/// package's `src/services/supervisor.ts`, which starts this binary as its child and names itself in `PPM_SHIM_PID`
/// (`scripts/npm-packages.ts` `tsEntryLauncher`). Then the unit's main process is that launcher, so the supervisor
/// also sends `MAINPID=<own pid>`: systemd signals and watches the supervisor, and a launcher that dies no longer stops
/// the unit. Only the launcher's direct child does: anything else that inherited the variable (or a stray
/// `NOTIFY_SOCKET`) must never take the unit's main PID.
pub fn ready_state(shim_pid: Option<&str>, parent_pid: u32, own_pid: u32) -> String {
    match shim_pid.and_then(|p| p.trim().parse::<u32>().ok()) {
        Some(shim) if shim == parent_pid && shim != own_pid => format!("MAINPID={own_pid}\nREADY=1"),
        _ => "READY=1".to_owned(),
    }
}

/// `ready_state` for this process.
pub fn ready_state_here() -> String {
    #[cfg(unix)]
    let parent = std::os::unix::process::parent_id();
    #[cfg(not(unix))]
    let parent = 0;
    ready_state(std::env::var("PPM_SHIM_PID").ok().as_deref(), parent, std::process::id())
}

/// Sends a notification datagram to `$NOTIFY_SOCKET` when set (Linux/Unix only).
/// Returns `Ok(())` when `NOTIFY_SOCKET` is unset, on non-Unix, or when delivery succeeds.
pub fn sd_notify(state: &str) -> Result<(), String> {
    #[cfg(unix)]
    {
        let Some(sock_path) = std::env::var("NOTIFY_SOCKET").ok().filter(|s| !s.is_empty()) else {
            return Ok(());
        };
        sd_notify_to(&sock_path, state)
    }
    #[cfg(not(unix))]
    {
        let _ = state;
        Ok(())
    }
}

#[cfg(unix)]
fn sd_notify_to(sock_path: &str, state: &str) -> Result<(), String> {
    use std::os::unix::net::UnixDatagram;
    let sock = UnixDatagram::unbound().map_err(|e| format!("socket error: {e}"))?;
    #[cfg(target_os = "linux")]
    if let Some(abstract_name) = sock_path.strip_prefix('@') {
        use std::os::linux::net::SocketAddrExt;
        use std::os::unix::net::SocketAddr;
        let addr = SocketAddr::from_abstract_name(abstract_name.as_bytes())
            .map_err(|e| format!("invalid abstract socket: {e}"))?;
        sock.send_to_addr(state.as_bytes(), &addr)
            .map_err(|e| format!("send_to failed: {e}"))?;
        return Ok(());
    }
    sock.send_to(state.as_bytes(), sock_path)
        .map_err(|e| format!("send_to failed: {e}"))?;
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::net::UnixDatagram;

    #[test]
    fn sends_datagram_to_bound_socket_and_reports_error_when_unbound() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("notify.sock");
        let receiver = UnixDatagram::bind(&sock_path).unwrap();
        receiver
            .set_read_timeout(Some(std::time::Duration::from_secs(1)))
            .unwrap();

        sd_notify_to(sock_path.to_str().unwrap(), "READY=1").unwrap();
        let mut buf = [0u8; 64];
        let (n, _) = receiver.recv_from(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"READY=1");

        // Unbound path fails cleanly
        let missing = dir.path().join("missing.sock");
        assert!(sd_notify_to(missing.to_str().unwrap(), "READY=1").is_err());
    }

    #[test]
    fn only_the_ts_entry_launchers_child_names_itself_the_main_pid() {
        // Started by the launcher: its child takes the unit's main PID with READY.
        assert_eq!(ready_state(Some("4100"), 4100, 4101), "MAINPID=4101\nREADY=1");
        // Started by systemd itself (no launcher), or by something else that inherited the variable.
        assert_eq!(ready_state(None, 1, 4101), "READY=1");
        assert_eq!(ready_state(Some("4100"), 4200, 4201), "READY=1");
        assert_eq!(ready_state(Some(""), 4100, 4101), "READY=1");
        assert_eq!(ready_state(Some("not-a-pid"), 4100, 4101), "READY=1");
        assert_eq!(ready_state(Some("4101"), 4101, 4101), "READY=1");
    }
}
