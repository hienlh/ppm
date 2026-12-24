use super::*;

const PPM_PORT: u16 = 8080;

fn opts() -> EgressOptions {
    EgressOptions {
        allow_localhost: true,
        allow_lan: true,
        blocked_local_ports: HashSet::from([PPM_PORT]),
        blocked_host_names: HashSet::new(),
    }
}

fn addrs(ips: &[&str], port: u16) -> Vec<SocketAddr> {
    ips.iter().map(|ip| SocketAddr::new(ip.parse().unwrap(), port)).collect()
}

fn judge(ips: &[&str], port: u16, name: &str) -> Resolved {
    judge_resolved(&addrs(ips, port), port, name, &opts())
}

#[test]
fn a_public_name_answered_only_with_unspecified_addresses_is_dns_blocked() {
    for ips in [&["0.0.0.0"][..], &["::"], &["0.0.0.0", "::"], &["::", "0.0.0.0"]] {
        assert_eq!(judge(ips, 443, "ads.example"), Resolved::DnsBlocked, "{ips:?}");
    }
}

#[test]
fn an_unspecified_address_beside_any_other_is_refused_with_the_banner() {
    for other in ["192.168.1.1", "127.0.0.1", "1.2.3.4", "169.254.169.254", "::ffff:0.0.0.0"] {
        for ips in [["0.0.0.0", other], [other, "0.0.0.0"]] {
            let got = judge(&ips, 443, "evil.example");
            assert!(matches!(got, Resolved::Refuse(_)), "{ips:?}: {got:?}");
        }
    }
    assert_eq!(judge(&["0.0.0.0", "127.0.0.1"], 443, "evil.example"), Resolved::Refuse("public-name-inward"));
    assert_eq!(judge(&["127.0.0.1"], 443, "evil.example"), Resolved::Refuse("public-name-inward"));
    assert_eq!(judge(&["::ffff:0.0.0.0"], 443, "evil.example"), Resolved::Refuse("public-name-inward"));
}

#[test]
fn ppms_own_port_keeps_its_banner() {
    assert_eq!(judge(&["0.0.0.0"], PPM_PORT, "evil.example"), Resolved::Refuse("own-port"));
    assert_eq!(judge(&["::"], PPM_PORT, "evil.example"), Resolved::Refuse("own-port"));
}

#[test]
fn local_names_are_judged_as_before() {
    assert_eq!(judge(&["0.0.0.0"], 443, "nas"), Resolved::Connect("0.0.0.0:443".parse().unwrap()));
    assert_eq!(judge(&["0.0.0.0"], PPM_PORT, "box.local"), Resolved::Refuse("own-port"));
}

/// One CONNECT through `handle_client`, the name resolving to `ips`; the guard's reply code.
async fn connect(
    name: &str,
    ips: &'static [&'static str],
    port: u16,
    tx: &broadcast::Sender<BlockedEvent>,
    rl: &Arc<Mutex<HashMap<String, Instant>>>,
) -> u8 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
    let (server, _) = listener.accept().await.unwrap();
    let guard = tokio::spawn(handle_client(
        server,
        Arc::new(Mutex::new(opts())),
        Arc::new(Notify::new()),
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
        tx.clone(),
        rl.clone(),
        move |_, port| async move { Ok(addrs(ips, port)) },
    ));
    let mut request = vec![5, 1, 0, 5, 1, 0, 3, name.len() as u8];
    request.extend_from_slice(name.as_bytes());
    request.extend_from_slice(&port.to_be_bytes());
    client.write_all(&request).await.unwrap();
    let mut reply = [0u8; 12];
    client.read_exact(&mut reply).await.unwrap();
    drop(client);
    guard.await.unwrap().unwrap();
    reply[3]
}

#[tokio::test]
async fn a_dns_blocked_name_is_refused_quietly_and_a_later_rebind_still_reports() {
    // 0.0.0.0 reaches loopback on Linux: a guard that connected would be accepted here.
    let target = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    target.set_nonblocking(true).unwrap();
    let port = target.local_addr().unwrap().port();
    let (tx, mut events) = broadcast::channel(8);
    let rl = Arc::new(Mutex::new(HashMap::new()));

    assert_eq!(connect("ads.example", &["0.0.0.0"], port, &tx, &rl).await, 0x02);
    assert!(events.try_recv().is_err(), "no banner");
    assert!(target.accept().is_err(), "no connection");

    assert_eq!(connect("ads.example", &["127.0.0.1"], port, &tx, &rl).await, 0x02);
    assert_eq!(events.try_recv().unwrap().reason, "public-name-inward");
    assert!(target.accept().is_err(), "no connection");
}

/// This machine's own LAN address: what it sends from towards an address elsewhere (no packet is sent).
/// `None`, said out loud, on a host with no private IPv4 route.
fn lan_ip() -> Option<Ipv4Addr> {
    let socket = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    let ip = socket.connect(("192.0.2.1", 9)).and_then(|()| socket.local_addr()).map(|from| from.ip());
    match ip {
        Ok(IpAddr::V4(ip)) if ip.is_private() => Some(ip),
        other => {
            eprintln!("skipped: no private IPv4 route ({other:?})");
            None
        }
    }
}

fn verdict(ip: &str, port: u16, name: Option<&str>, opts: &EgressOptions) -> Result<(), &'static str> {
    check_ip_policy(ip.parse().unwrap(), port, name, opts)
}

#[test]
fn ppms_port_is_refused_on_this_machines_own_address_with_the_lan_allowed() {
    let Some(own) = lan_ip().map(|ip| ip.to_string()) else { return };
    assert_eq!(verdict(&own, PPM_PORT, None, &opts()), Err("own-port"));
    assert_eq!(verdict(&format!("::ffff:{own}"), PPM_PORT, None, &opts()), Err("own-port"));
    assert_eq!(verdict(&own, PPM_PORT, Some("box.local"), &opts()), Err("own-port"));
    assert_eq!(verdict(&own, 3000, Some("evil.example"), &opts()), Err("public-name-inward"));
}

#[test]
fn this_machines_own_address_follows_the_localhost_switch() {
    let Some(own) = lan_ip().map(|ip| ip.to_string()) else { return };
    let no_localhost = EgressOptions { allow_localhost: false, ..opts() };
    assert_eq!(verdict(&own, 3000, None, &no_localhost), Err("private-address"));
    let no_lan = EgressOptions { allow_lan: false, ..opts() };
    assert_eq!(verdict(&own, 3000, None, &no_lan), Ok(()));
}

#[test]
fn another_machines_address_on_ppms_port_is_the_lans() {
    let Some([a, b, c, _]) = lan_ip().map(|ip| ip.octets()) else { return };
    let other = (2..254)
        .rev()
        .map(|d| Ipv4Addr::new(a, b, c, d))
        .find(|ip| std::net::UdpSocket::bind((*ip, 0)).is_err())
        .expect("an address this machine does not have")
        .to_string();
    assert_eq!(verdict(&other, PPM_PORT, None, &opts()), Ok(()));
}

#[test]
fn an_ipv4_address_carried_in_ipv6_is_judged_as_that_address() {
    for ip in [
        "::127.0.0.1",                 // compatible
        "64:ff9b::7f00:1",             // NAT64
        "64:ff9b:1::7f00:1",           // local-use NAT64
        "2002:7f00:1::",               // 6to4
        "2001:0:808:808::80ff:fffe",   // Teredo, client 127.0.0.1
        "2001:0:7f00:1::f7f7:f7f7",    // Teredo, server 127.0.0.1
    ] {
        assert_eq!(verdict(ip, PPM_PORT, None, &opts()), Err("own-port"), "{ip}");
    }
    assert_eq!(verdict("64:ff9b::a9fe:a9fe", 80, None, &opts()), Err("metadata"));
    assert_eq!(verdict("2002:c0a8:0101::", 80, Some("evil.example"), &opts()), Err("public-name-inward"));
    assert_eq!(verdict("64:ff9b::808:808", PPM_PORT, Some("dns.example"), &opts()), Ok(()));
    // The unspecified and loopback addresses themselves are not "compatible" IPv4.
    assert_eq!(verdict("::1", 3000, None, &opts()), Ok(()));
    assert_eq!(verdict("::", PPM_PORT, None, &opts()), Err("own-port"));
}
