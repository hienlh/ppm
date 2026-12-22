//! In-process SOCKS5 egress guard (`egress-process.ts`, `socks5-server.ts`, `address-policy.ts`).
//! Every connection from PPM's browser passes through this loopback SOCKS5 proxy.
use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{broadcast, Notify},
    task::JoinHandle,
};

pub const EGRESS_CANARY_HOST: &str = "ppm-egress-canary.invalid";
const BLOCK_REPORT_EVERY: Duration = Duration::from_secs(5);
const METADATA_HOSTS: [&str; 5] = [
    "metadata.google.internal",
    "metadata.goog",
    "metadata",
    "instance-data",
    "metadata.azure.internal",
];

#[derive(Debug, Clone)]
pub struct EgressOptions {
    pub allow_localhost: bool,
    pub allow_lan: bool,
    pub blocked_local_ports: HashSet<u16>,
    pub blocked_host_names: HashSet<String>,
}

#[derive(Debug, Clone)]
pub struct BlockedEvent {
    pub url: String,
    pub reason: &'static str,
}

pub struct EgressGuard {
    pub port: u16,
    opts: Arc<Mutex<EgressOptions>>,
    canary: Arc<Notify>,
    canary_seen: Arc<std::sync::atomic::AtomicBool>,
    blocked_tx: broadcast::Sender<BlockedEvent>,
    task: JoinHandle<()>,
}

impl EgressGuard {
    pub async fn start(opts: EgressOptions) -> Result<Self, String> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|e| format!("failed to bind egress guard: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("egress local_addr failed: {e}"))?
            .port();
        let opts = Arc::new(Mutex::new(opts));
        let canary = Arc::new(Notify::new());
        let canary_seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (blocked_tx, _) = broadcast::channel(64);
        let rate_limit = Arc::new(Mutex::new(HashMap::<String, Instant>::new()));

        let opts_c = opts.clone();
        let canary_c = canary.clone();
        let canary_seen_c = canary_seen.clone();
        let blocked_c = blocked_tx.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                #[cfg(windows)]
                crate::storage::platform_win::clear_socket_inherit(&stream);
                let o = opts_c.clone();
                let c = canary_c.clone();
                let cs = canary_seen_c.clone();
                let b = blocked_c.clone();
                let rl = rate_limit.clone();
                tokio::spawn(async move {
                    let _ = handle_client(stream, o, c, cs, b, rl, lookup).await;
                });
            }
        });

        Ok(Self {
            port,
            opts,
            canary,
            canary_seen,
            blocked_tx,
            task,
        })
    }

    pub fn update(&self, opts: EgressOptions) {
        *self.opts.lock().unwrap() = opts;
    }

    pub fn subscribe_blocked(&self) -> broadcast::Receiver<BlockedEvent> {
        self.blocked_tx.subscribe()
    }

    pub fn canary_handle(&self) -> (Arc<Notify>, Arc<std::sync::atomic::AtomicBool>) {
        (self.canary.clone(), self.canary_seen.clone())
    }

    pub fn stop(&self) {
        self.task.abort();
    }
}

impl Drop for EgressGuard {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn is_local_name(name: &str) -> bool {
    let n = name.trim().to_ascii_lowercase();
    let n = n.trim_end_matches('.');
    if n.is_empty() {
        return false;
    }
    if !n.contains('.') {
        return true;
    }
    [".local", ".lan", ".home.arpa", ".internal", ".localhost", ".ts.net"]
        .iter()
        .any(|s| n.ends_with(s))
}

fn is_metadata_host(name: &str) -> bool {
    let n = name.trim().to_ascii_lowercase();
    let n = n.trim_end_matches('.');
    METADATA_HOSTS.contains(&n)
}

fn is_metadata_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4 == Ipv4Addr::new(169, 254, 169, 254) || v4 == Ipv4Addr::new(100, 100, 100, 200)
        }
        IpAddr::V6(v6) => v6 == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x254),
    }
}

fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_unspecified(),
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unspecified(),
    }
}

fn is_private_or_lan_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_multicast()
                || (a == 100 && (64..=127).contains(&b))
        }
        IpAddr::V6(v6) => {
            let seg0 = v6.segments()[0];
            v6.is_unique_local()
                || (seg0 & 0xffc0) == 0xfe80
                || v6.is_multicast()
        }
    }
}

/// Whether `ip` is an address of this machine. PPM listens on all of them, not on loopback alone.
/// The kernel is asked, not an interface list: PPM also answers on interfaces that are not RUNNING.
fn is_own_ip(ip: IpAddr) -> bool {
    if ip.is_multicast() || matches!(ip, IpAddr::V4(v4) if v4.is_broadcast()) {
        return false;
    }
    let (any, nobodys): (IpAddr, IpAddr) = match ip {
        IpAddr::V4(_) => (Ipv4Addr::UNSPECIFIED.into(), Ipv4Addr::new(192, 0, 2, 1).into()),
        IpAddr::V6(_) => (Ipv6Addr::UNSPECIFIED.into(), Ipv6Addr::new(0x2001, 0x0db8, 0, 0, 0, 0, 0, 1).into()),
    };
    // Towards one of its own addresses the kernel sends from that address. Nothing is sent by asking.
    let sends_from_itself = UdpSocket::bind((any, 0))
        .and_then(|s| s.connect((ip, 9)).and_then(|()| s.local_addr()))
        .is_ok_and(|from| from.ip() == ip);
    // A second IPv4 on a Linux interface sends from the first one, but it can be bound. Binding proves nothing
    // where net.ipv4.ip_nonlocal_bind lets anything be bound (an address nobody here has shows that); such a
    // second address then goes unseen.
    let bindable = |ip: IpAddr| UdpSocket::bind((ip, 0)).is_ok();
    sends_from_itself || (bindable(ip) && !bindable(nobodys))
}

/// The IPv4 addresses an IPv6 address really reaches (`address-policy.ts` `embeddedV4`).
fn carried_ipv4(ip: IpAddr) -> Vec<Ipv4Addr> {
    let IpAddr::V6(v6) = ip else { return Vec::new() };
    let n = u128::from(v6);
    if n <= 1 {
        return Vec::new(); // `::` and `::1` are themselves
    }
    let low = n as u32;
    let top96 = n >> 32;
    let carried = if top96 == 0xffff || top96 == 0 || top96 == 0x0064_ff9b << 64 || n >> 80 == 0x0064_ff9b_0001 {
        vec![low] // mapped, compatible, NAT64 64:ff9b::/96, local-use NAT64 64:ff9b:1::/48
    } else if n >> 112 == 0x2002 {
        vec![(n >> 80) as u32] // 6to4
    } else if n >> 96 == 0x2001_0000 {
        vec![(n >> 64) as u32, !low] // Teredo: server, client
    } else {
        Vec::new()
    };
    carried.into_iter().map(Ipv4Addr::from).collect()
}

/// The verdict on an address and on every IPv4 address it carries: the most telling refusal of them.
pub(crate) fn check_ip_policy(
    ip: IpAddr,
    port: u16,
    hostname: Option<&str>,
    opts: &EgressOptions,
) -> Result<(), &'static str> {
    let rank = |reason: &&str| match *reason {
        "metadata" => 3,
        "own-port" => 2,
        "public-name-inward" => 1,
        _ => 0,
    };
    carried_ipv4(ip)
        .into_iter()
        .map(IpAddr::V4)
        .chain([ip])
        .filter_map(|ip| check_one_address(ip, port, hostname, opts).err())
        .max_by_key(rank)
        .map_or(Ok(()), Err)
}

fn check_one_address(
    ip: IpAddr,
    port: u16,
    hostname: Option<&str>,
    opts: &EgressOptions,
) -> Result<(), &'static str> {
    if is_metadata_ip(ip) {
        return Err("metadata");
    }
    if is_loopback_ip(ip) || is_own_ip(ip) {
        if opts.blocked_local_ports.contains(&port) {
            return Err("own-port");
        }
        if hostname.is_some_and(|h| !is_local_name(h)) {
            return Err("public-name-inward");
        }
        if !opts.allow_localhost {
            return Err("private-address");
        }
        return Ok(());
    }
    if is_private_or_lan_ip(ip) {
        if hostname.is_some_and(|h| !is_local_name(h)) {
            return Err("public-name-inward");
        }
        if !opts.allow_lan {
            return Err("private-address");
        }
        return Ok(());
    }
    Ok(())
}

#[derive(Debug, PartialEq)]
enum Resolved {
    Connect(SocketAddr),
    Refuse(&'static str),
    /// Refused like the rest, but with no banner.
    DnsBlocked,
}

/// What to do with a name's addresses (`resolved` is not empty).
fn judge_resolved(resolved: &[SocketAddr], port: u16, name: &str, opts: &EgressOptions) -> Resolved {
    // An ad-blocking DNS answers 0.0.0.0 / :: for a name it blocks, which is not rebinding. PPM's own ports keep
    // their banner: 0.0.0.0 reaches loopback.
    if !is_local_name(name)
        && !opts.blocked_local_ports.contains(&port)
        && resolved.iter().all(|a| a.ip().is_unspecified())
    {
        return Resolved::DnsBlocked;
    }
    for addr in resolved {
        if let Err(reason) = check_ip_policy(addr.ip(), port, Some(name), opts) {
            return Resolved::Refuse(reason);
        }
    }
    Resolved::Connect(resolved[0])
}

async fn lookup(name: String, port: u16) -> std::io::Result<Vec<SocketAddr>> {
    tokio::net::lookup_host((name.as_str(), port)).await.map(Iterator::collect)
}

async fn send_reply(stream: &mut TcpStream, rep: u8) {
    let reply = [0x05, rep, 0x00, 0x01, 0, 0, 0, 0, 0, 0];
    let _ = stream.write_all(&reply).await;
}

fn emit_blocked(
    tx: &broadcast::Sender<BlockedEvent>,
    rl: &Mutex<HashMap<String, Instant>>,
    host: &str,
    port: u16,
    reason: &'static str,
) {
    let key = format!("{host}:{port}");
    if report_due(rl, &key) {
        let _ = tx.send(BlockedEvent { url: key, reason });
    }
}

/// Whether `key` has not been reported for `BLOCK_REPORT_EVERY`; marks it reported.
fn report_due(rl: &Mutex<HashMap<String, Instant>>, key: &str) -> bool {
    let mut map = rl.lock().unwrap();
    let now = Instant::now();
    if map
        .get(key)
        .is_some_and(|at| now.saturating_duration_since(*at) < BLOCK_REPORT_EVERY)
    {
        return false;
    }
    if map.len() > 512 {
        map.clear();
    }
    map.insert(key.to_string(), now);
    true
}

async fn handle_client<R: std::future::Future<Output = std::io::Result<Vec<SocketAddr>>>>(
    mut client: TcpStream,
    opts: Arc<Mutex<EgressOptions>>,
    canary: Arc<Notify>,
    canary_seen: Arc<std::sync::atomic::AtomicBool>,
    blocked_tx: broadcast::Sender<BlockedEvent>,
    rate_limit: Arc<Mutex<HashMap<String, Instant>>>,
    resolve: impl FnOnce(String, u16) -> R,
) -> std::io::Result<()> {
    let mut head = [0u8; 2];
    client.read_exact(&mut head).await?;
    if head[0] != 0x05 {
        return Ok(());
    }
    let nmethods = head[1] as usize;
    let mut methods = vec![0u8; nmethods];
    client.read_exact(&mut methods).await?;
    if !methods.contains(&0x00) {
        client.write_all(&[0x05, 0xff]).await?;
        return Ok(());
    }
    client.write_all(&[0x05, 0x00]).await?;

    let mut req = [0u8; 4];
    client.read_exact(&mut req).await?;
    if req[0] != 0x05 || req[1] != 0x01 {
        send_reply(&mut client, 0x07).await;
        return Ok(());
    }
    let (host_str, literal_ip): (String, Option<IpAddr>) = match req[3] {
        0x01 => {
            let mut buf = [0u8; 4];
            client.read_exact(&mut buf).await?;
            let ip = IpAddr::V4(Ipv4Addr::from(buf));
            (ip.to_string(), Some(ip))
        }
        0x03 => {
            let mut len = [0u8; 1];
            client.read_exact(&mut len).await?;
            let mut buf = vec![0u8; len[0] as usize];
            client.read_exact(&mut buf).await?;
            let name = String::from_utf8_lossy(&buf).into_owned();
            let parsed = name.parse::<IpAddr>().ok();
            (name, parsed)
        }
        0x04 => {
            let mut buf = [0u8; 16];
            client.read_exact(&mut buf).await?;
            let ip = IpAddr::V6(Ipv6Addr::from(buf));
            (ip.to_string(), Some(ip))
        }
        _ => {
            send_reply(&mut client, 0x08).await;
            return Ok(());
        }
    };
    let mut port_buf = [0u8; 2];
    client.read_exact(&mut port_buf).await?;
    let port = u16::from_be_bytes(port_buf);

    let normalized = host_str.trim().to_ascii_lowercase();
    let normalized = normalized.trim_end_matches('.');
    if literal_ip.is_none() && normalized == EGRESS_CANARY_HOST {
        send_reply(&mut client, 0x00).await;
        let mut head = Vec::new();
        let mut buf = [0u8; 1024];
        let _ = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match client.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        head.extend_from_slice(&buf[..n]);
                        if head.windows(4).any(|w| w == b"\r\n\r\n") || head.len() > 8192 {
                            break;
                        }
                    }
                }
            }
        })
        .await;
        let _ = client
            .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")
            .await;
        let _ = client.shutdown().await;
        canary_seen.store(true, std::sync::atomic::Ordering::SeqCst);
        canary.notify_waiters();
        return Ok(());
    }

    let snapshot = opts.lock().unwrap().clone();
    if is_metadata_host(normalized) {
        emit_blocked(&blocked_tx, &rate_limit, &host_str, port, "metadata");
        send_reply(&mut client, 0x02).await;
        return Ok(());
    }
    if snapshot.blocked_host_names.contains(normalized) {
        emit_blocked(&blocked_tx, &rate_limit, &host_str, port, "own-port");
        send_reply(&mut client, 0x02).await;
        return Ok(());
    }

    let target_addr: SocketAddr = if let Some(ip) = literal_ip {
        if let Err(reason) = check_ip_policy(ip, port, None, &snapshot) {
            emit_blocked(&blocked_tx, &rate_limit, &host_str, port, reason);
            send_reply(&mut client, 0x02).await;
            return Ok(());
        }
        SocketAddr::new(ip, port)
    } else {
        let resolved = match resolve(normalized.to_string(), port).await {
            Ok(addrs) => addrs,
            Err(_) => {
                emit_blocked(&blocked_tx, &rate_limit, &host_str, port, "dns-failed");
                send_reply(&mut client, 0x04).await;
                return Ok(());
            }
        };
        if resolved.is_empty() {
            emit_blocked(&blocked_tx, &rate_limit, &host_str, port, "dns-failed");
            send_reply(&mut client, 0x04).await;
            return Ok(());
        }
        match judge_resolved(&resolved, port, normalized, &snapshot) {
            Resolved::Connect(addr) => addr,
            Resolved::Refuse(reason) => {
                emit_blocked(&blocked_tx, &rate_limit, &host_str, port, reason);
                send_reply(&mut client, 0x02).await;
                return Ok(());
            }
            Resolved::DnsBlocked => {
                // A key of its own: a later refusal of the same host:port must still reach the banner.
                if report_due(&rate_limit, &format!("dns-blocked|{host_str}")) {
                    log_debug!("web-browser", "{host_str:?} is blocked by DNS (0.0.0.0 / ::)");
                }
                send_reply(&mut client, 0x02).await;
                return Ok(());
            }
        }
    };

    let mut upstream = match tokio::time::timeout(Duration::from_secs(10), TcpStream::connect(target_addr)).await {
        Ok(Ok(s)) => s,
        _ => {
            send_reply(&mut client, 0x05).await;
            return Ok(());
        }
    };
    send_reply(&mut client, 0x00).await;
    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
    Ok(())
}

#[cfg(test)]
#[path = "egress_tests.rs"]
mod tests;
