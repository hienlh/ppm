//! Raw TCP edge forwarder (`__edge__ <publicPort> <host>`) and `.server-port` target resolver
//! (`b22b8718:src/services/edge-forwarder.ts` & `edge-target-resolver.ts`).
//!
//! CRITICAL INVARIANT: this process MUST NEVER spawn any child process, so its listening socket
//! handle can never be inherited and turned into a Windows zombie port.
use crate::storage;
use crate::supervisor::state::server_port_file;
use std::{
    fs,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::{
    io::copy_bidirectional,
    net::{TcpListener, TcpStream},
};

const CONNECT_RETRY_MS: u64 = 250;
const CONNECT_WINDOW_MS: u64 = 5_000;

/// Hook for future Windows edge memory-recycle policy (not implemented in this slice).
#[allow(dead_code)]
pub trait EdgeRecycleHook: Send + Sync {
    fn on_tick(&self, _open_connections: usize) -> bool {
        false
    }
}

#[derive(Default)]
#[allow(dead_code)]
pub struct NoopEdgeRecycleHook;
impl EdgeRecycleHook for NoopEdgeRecycleHook {}

/// Read `<home>/.server-port` and validate it is a non-zero TCP port.
pub fn resolve_target_port(home: &Path) -> Option<u16> {
    let raw = fs::read_to_string(server_port_file(home)).ok()?;
    let port: u16 = raw.trim().parse().ok()?;
    (port > 0).then_some(port)
}

pub fn parse_bind_ip(host: &str) -> IpAddr {
    match host {
        "localhost" => IpAddr::V4(Ipv4Addr::LOCALHOST),
        other => other.parse().unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
    }
}

async fn connect_target_with_retry(home: &Path, window: Duration) -> Option<TcpStream> {
    let deadline = Instant::now() + window;
    loop {
        if let Some(port) = resolve_target_port(home) {
            if let Ok(stream) = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await {
                let _ = stream.set_nodelay(true);
                return Some(stream);
            }
        }
        if Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(CONNECT_RETRY_MS)).await;
    }
}

async fn proxy_connection(mut client: TcpStream, home: PathBuf) {
    let _ = client.set_nodelay(true);
    let Some(mut upstream) =
        connect_target_with_retry(&home, Duration::from_millis(CONNECT_WINDOW_MS)).await
    else {
        return;
    };
    let _ = copy_bidirectional(&mut client, &mut upstream).await;
}

/// Entry point for `<bin> __edge__ <publicPort> <host>`.
pub async fn run_edge(home: PathBuf, public_port: u16, host: String) -> storage::Result<()> {
    #[cfg(windows)]
    crate::win_proc_tree::priority::log_priority_raise("edge");
    if public_port == 0 {
        return Err("Invalid public port: 0".into());
    }
    let ip = parse_bind_ip(&host);
    let listener = TcpListener::bind(SocketAddr::new(ip, public_port)).await?;
    eprintln!("[edge] Listening on {host}:{public_port}");

    #[cfg(unix)]
    let shutdown = async {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate()).ok();
        let mut int = signal(SignalKind::interrupt()).ok();
        tokio::select! {
            _ = async { if let Some(s) = term.as_mut() { s.recv().await; } else { std::future::pending::<()>().await; } } => {}
            _ = async { if let Some(s) = int.as_mut() { s.recv().await; } else { std::future::pending::<()>().await; } } => {}
        }
    };
    #[cfg(windows)]
    let shutdown = async {
        use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close, ctrl_shutdown};
        let mut c = ctrl_c().ok();
        let mut b = ctrl_break().ok();
        let mut cl = ctrl_close().ok();
        let mut sh = ctrl_shutdown().ok();
        tokio::select! {
            _ = async { if let Some(s) = c.as_mut() { s.recv().await; } else { std::future::pending::<()>().await; } } => {}
            _ = async { if let Some(s) = b.as_mut() { s.recv().await; } else { std::future::pending::<()>().await; } } => {}
            _ = async { if let Some(s) = cl.as_mut() { s.recv().await; } else { std::future::pending::<()>().await; } } => {}
            _ = async { if let Some(s) = sh.as_mut() { s.recv().await; } else { std::future::pending::<()>().await; } } => {}
        }
    };

    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            _ = &mut shutdown => break,
            res = listener.accept() => {
                let Ok((client, _)) = res else { continue };
                let h = home.clone();
                tokio::spawn(proxy_connection(client, h));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::supervisor::stopped_page::StoppedPageHandle;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn resolve_target_port_rejects_invalid_and_zero() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(resolve_target_port(dir.path()), None);
        fs::write(server_port_file(dir.path()), "0").unwrap();
        assert_eq!(resolve_target_port(dir.path()), None);
        fs::write(server_port_file(dir.path()), "abc").unwrap();
        assert_eq!(resolve_target_port(dir.path()), None);
        fs::write(server_port_file(dir.path()), "41234\n").unwrap();
        assert_eq!(resolve_target_port(dir.path()), Some(41234));
    }

    #[tokio::test]
    async fn edge_forwards_to_stopped_page_via_server_port_file() {
        let dir = tempfile::tempdir().unwrap();
        let stopped = StoppedPageHandle::start(dir.path(), 0, "127.0.0.1").await.unwrap();

        let edge_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let edge_port = edge_listener.local_addr().unwrap().port();
        let home = dir.path().to_path_buf();
        let task = tokio::spawn(async move {
            if let Ok((client, _)) = edge_listener.accept().await {
                proxy_connection(client, home).await;
            }
        });

        let mut s = TcpStream::connect(("127.0.0.1", edge_port)).await.unwrap();
        s.write_all(b"GET /api/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        drop(s);
        assert!(resp.starts_with("HTTP/1.1 503"));
        assert!(resp.contains(r#"{"status":"stopped"}"#));

        let _ = task.await;
        stopped.stop().await;
    }
}
