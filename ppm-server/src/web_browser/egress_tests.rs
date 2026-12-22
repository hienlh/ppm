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
