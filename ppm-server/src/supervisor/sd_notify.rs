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
}
