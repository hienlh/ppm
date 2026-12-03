//! Raw TCP edge forwarder (`__edge__ <publicPort> <host>`) and `.server-port` target resolver
//! (`b22b8718:src/services/edge-forwarder.ts` & `edge-target-resolver.ts`).
//!
//! CRITICAL INVARIANT: this process MUST NEVER spawn any child process, so its listening socket
//! handle can never be inherited and turned into a Windows zombie port.
use crate::storage;
use crate::supervisor::recycle::{
    edge_over_limit, edge_recycle_check_ms, edge_recycle_limit_mb, read_process_private_mb,
    should_recycle_edge, EDGE_RECYCLE_CONFIRM_READINGS, EDGE_RECYCLE_EXIT_CODE,
    EDGE_RECYCLE_QUIET_CONNECTIONS,
};
use crate::supervisor::state::server_port_file;
use std::{
    fs,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU32, AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::{
    io::copy_bidirectional,
    net::{TcpListener, TcpStream},
    sync::watch,
};

const CONNECT_RETRY_MS: u64 = 250;
const CONNECT_WINDOW_MS: u64 = 5_000;

/// Edge memory-recycle hook (`edge-recycle-policy.ts`).
pub trait EdgeRecycleHook: Send + Sync {
    /// Returns `Some(private_mb)` when the edge should release its port and recycle now.
    fn on_tick(&self, open_connections: usize) -> Option<u64>;
}

/// Live OS-backed edge recycle policy (`watchForRecycle` in `edge-forwarder.ts`).
pub struct LiveEdgeRecycleHook {
    limit_mb: u64,
    quiet_connections: usize,
    confirm_readings: u32,
    over_streak: AtomicU32,
    read_private_mb: Box<dyn Fn() -> Option<u64> + Send + Sync>,
}

impl LiveEdgeRecycleHook {
    pub fn new(limit_mb: u64) -> Self {
        Self::with_reader(
            limit_mb,
            EDGE_RECYCLE_QUIET_CONNECTIONS,
            EDGE_RECYCLE_CONFIRM_READINGS,
            Box::new(|| read_process_private_mb(std::process::id())),
        )
    }

    pub fn with_reader(
        limit_mb: u64,
        quiet_connections: usize,
        confirm_readings: u32,
        read_private_mb: Box<dyn Fn() -> Option<u64> + Send + Sync>,
    ) -> Self {
        Self {
            limit_mb,
            quiet_connections,
            confirm_readings,
            over_streak: AtomicU32::new(0),
            read_private_mb,
        }
    }
}

impl EdgeRecycleHook for LiveEdgeRecycleHook {
    fn on_tick(&self, open_connections: usize) -> Option<u64> {
        let private_mb = (self.read_private_mb)();
        let streak = if edge_over_limit(private_mb, Some(self.limit_mb)) {
            self.over_streak.fetch_add(1, Ordering::Relaxed) + 1
        } else {
            self.over_streak.store(0, Ordering::Relaxed);
            0
        };
        if streak >= self.confirm_readings
            && should_recycle_edge(
                private_mb,
                open_connections,
                Some(self.limit_mb),
                self.quiet_connections,
            )
        {
            private_mb
        } else {
            None
        }
    }
}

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

struct OpenConnGuard(Arc<AtomicUsize>);

impl OpenConnGuard {
    fn acquire(counter: Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        Self(counter)
    }
}

impl Drop for OpenConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

async fn proxy_connection(
    mut client: TcpStream,
    home: PathBuf,
    open_conns: Arc<AtomicUsize>,
    mut close_rx: watch::Receiver<bool>,
) {
    let _guard = OpenConnGuard::acquire(open_conns);
    let _ = client.set_nodelay(true);
    let upstream = tokio::select! {
        biased;
        _ = close_rx.changed() => return,
        res = connect_target_with_retry(&home, Duration::from_millis(CONNECT_WINDOW_MS)) => res,
    };
    let Some(mut upstream) = upstream else {
        return;
    };
    tokio::select! {
        biased;
        _ = close_rx.changed() => {}
        _ = copy_bidirectional(&mut client, &mut upstream) => {}
    }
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
    let limit_mb = edge_recycle_limit_mb();
    match limit_mb {
        Some(lim) => eprintln!("[edge] Listening on {host}:{public_port} (recycles above {lim}MB private)"),
        None => eprintln!("[edge] Listening on {host}:{public_port}"),
    }

    let open_conns = Arc::new(AtomicUsize::new(0));
    let (close_tx, close_rx) = watch::channel(false);
    let (recycle_tx, mut recycle_rx) = watch::channel(false);

    if let Some(lim) = limit_mb {
        let hook = LiveEdgeRecycleHook::new(lim);
        let conns = open_conns.clone();
        let rtx = recycle_tx.clone();
        let check_ms = edge_recycle_check_ms();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(check_ms));
            interval.tick().await; // skip immediate tick
            loop {
                interval.tick().await;
                let cur = conns.load(Ordering::Relaxed);
                if let Some(private_mb) = hook.on_tick(cur) {
                    eprintln!(
                        "[edge] Recycling: private {private_mb}MB >= {lim}MB with {cur} open connection(s) — releasing the port for a fresh edge"
                    );
                    let _ = rtx.send(true);
                    break;
                }
            }
        });
    }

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
    let mut should_recycle = false;
    loop {
        tokio::select! {
            _ = &mut shutdown => break,
            Ok(()) = recycle_rx.changed() => {
                if *recycle_rx.borrow() {
                    should_recycle = true;
                    break;
                }
            }
            res = listener.accept() => {
                let Ok((client, _)) = res else { continue };
                let h = home.clone();
                let c = open_conns.clone();
                let rx = close_rx.clone();
                tokio::spawn(proxy_connection(client, h, c, rx));
            }
        }
    }
    // Release the listening socket and drop open clients before exiting.
    drop(listener);
    let _ = close_tx.send(true);
    if should_recycle {
        tokio::task::yield_now().await;
        std::process::exit(EDGE_RECYCLE_EXIT_CODE);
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
            let (_tx, rx) = watch::channel(false);
            if let Ok((client, _)) = edge_listener.accept().await {
                proxy_connection(client, home, Arc::new(AtomicUsize::new(0)), rx).await;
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

    #[test]
    fn live_edge_recycle_hook_confirms_two_readings_and_respects_quiet_connections() {
        let reading = Arc::new(std::sync::Mutex::new(Some(1600u64)));
        let r = reading.clone();
        let hook = LiveEdgeRecycleHook::with_reader(
            1536,
            2,
            2,
            Box::new(move || *r.lock().unwrap()),
        );
        // 1st over-limit reading: not yet confirmed.
        assert_eq!(hook.on_tick(0), None);
        // Dip below limit resets streak.
        *reading.lock().unwrap() = Some(1500);
        assert_eq!(hook.on_tick(0), None);
        // 1st over-limit again, then 2nd with 3 open connections (busy -> defers).
        *reading.lock().unwrap() = Some(1600);
        assert_eq!(hook.on_tick(0), None);
        assert_eq!(hook.on_tick(3), None);
        // Now 2 open connections (quiet threshold) -> recycles!
        assert_eq!(hook.on_tick(2), Some(1600));
    }
}
