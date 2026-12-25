//! Which Tailscale peers are online, read from `tailscale status --json` (ppm/404 P2: the Assistant's live state and
//! its "machine is back" notice). Only the fields needed are parsed: host name, DNS name, online, last seen. The CLI is
//! asked at most once a minute (cached) with a short timeout, and a missing binary or a failed read is reported as such,
//! never as "offline".
use serde_json::Value;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const TIMEOUT_MS: u64 = 3_000;
const CACHE_FOR: Duration = Duration::from_secs(60);

/// One peer as Tailscale reports it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Peer {
    pub host: String,
    /// The first label of its MagicDNS name (`hienlh-mbp` of `hienlh-mbp.tail1234.ts.net.`), lower-case.
    pub dns: String,
    pub online: bool,
    /// When the control server last saw it, in ms; `None` when Tailscale gives none (an online peer often has none).
    pub last_seen_ms: Option<i64>,
}

/// The peers in a `tailscale status --json` document (not the machine itself).
pub(crate) fn parse_peers(status: &Value) -> Vec<Peer> {
    let Some(peers) = status.get("Peer").and_then(Value::as_object) else {
        return Vec::new();
    };
    peers
        .values()
        .map(|p| Peer {
            // A peer's host name is set by whoever owns that machine (a shared node may be someone else's): kept short and
            // free of control characters before it reaches the Assistant's context.
            host: p.get("HostName").and_then(Value::as_str).unwrap_or("").chars().filter(|c| !c.is_control()).take(64).collect(),
            dns: p
                .get("DNSName")
                .and_then(Value::as_str)
                .and_then(|d| d.split('.').next())
                .unwrap_or("")
                .to_ascii_lowercase(),
            online: p.get("Online").and_then(Value::as_bool).unwrap_or(false),
            last_seen_ms: p
                .get("LastSeen")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<jiff::Timestamp>().ok())
                .map(|t| t.as_millisecond())
                // Tailscale writes the zero time "0001-01-01T00:00:00Z" for "never/now".
                .filter(|ms| *ms > 0),
        })
        .collect()
}

/// Why the peers say nothing about the watched machines: Tailscale on this machine is not running (stopped, logged out,
/// needing a login). Its peers then read as offline, which would be blamed on them.
pub(crate) fn backend_problem(status: &Value) -> Option<String> {
    match status.get("BackendState").and_then(Value::as_str) {
        None | Some("Running") => None,
        Some(state) => Some(format!("Tailscale on this machine is not running ({})", state.chars().filter(|c| c.is_ascii_alphanumeric()).take(30).collect::<String>())),
    }
}

/// The peer a watched machine names: by host name (case-insensitive) or by its MagicDNS label. When several match (an
/// old node left after a reinstall, a node shared from another tailnet), an online one wins, then the one seen last.
pub(crate) fn find<'a>(peers: &'a [Peer], name: &str) -> Option<&'a Peer> {
    let want = name.trim().to_ascii_lowercase();
    peers
        .iter()
        .filter(|p| p.host.to_ascii_lowercase() == want || (!p.dns.is_empty() && p.dns == want))
        .max_by_key(|p| (p.online, p.last_seen_ms.unwrap_or(0)))
}

/// The last read and when it was taken.
type Cached = Option<(Instant, Result<Vec<Peer>, String>)>;
static CACHE: Mutex<Cached> = Mutex::new(None);

/// The peers, read at most once a minute. `Err` says why they could not be read (no `tailscale` binary, a timeout, an
/// error from the CLI), so the caller can say "unknown" rather than guess.
pub(crate) async fn peers() -> Result<Vec<Peer>, String> {
    if let Some((at, r)) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        if at.elapsed() < CACHE_FOR {
            return r.clone();
        }
    }
    let r = match super::tailscale_cli::tailscale_binary() {
        None => Err("tailscale is not installed".to_owned()),
        Some(bin) => {
            let argv = vec![bin.to_string_lossy().into_owned(), "status".into(), "--json".into()];
            match super::tailscale_cli::run_json(&argv, TIMEOUT_MS).await {
                Ok(v) => match backend_problem(&v) {
                    Some(problem) => Err(problem),
                    None => Ok(parse_peers(&v)),
                },
                Err(e) => {
                    let e = e.trim();
                    Err(if e.is_empty() { "tailscale status failed".to_owned() } else { e.chars().filter(|c| !c.is_control()).take(120).collect() })
                }
            }
        }
    };
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), r.clone()));
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn status() -> Value {
        json!({
            "Self": {"HostName": "HIEN-PC", "Online": true},
            "Peer": {
                "nodekey:aaa": {"HostName": "Hieren's MacBook Pro", "DNSName": "hienlh-mbp.tail1234.ts.net.", "Online": false,
                                "LastSeen": "2026-12-19T03:36:12Z"},
                "nodekey:bbb": {"HostName": "contabo", "DNSName": "contabo.tail1234.ts.net.", "Online": true,
                                "LastSeen": "0001-01-01T00:00:00Z"}
            }
        })
    }

    #[test]
    fn peers_carry_host_dns_label_online_and_last_seen() {
        let mut peers = parse_peers(&status());
        peers.sort_by(|a, b| a.host.cmp(&b.host));
        assert_eq!(peers.len(), 2, "the machine itself is not a peer");
        assert_eq!(peers[0].host, "Hieren's MacBook Pro");
        assert_eq!(peers[0].dns, "hienlh-mbp");
        assert!(!peers[0].online);
        assert_eq!(peers[0].last_seen_ms, Some("2026-12-19T03:36:12Z".parse::<jiff::Timestamp>().unwrap().as_millisecond()));
        assert!(peers[1].online);
        assert_eq!(peers[1].last_seen_ms, None, "the zero time means no last-seen");
    }

    #[test]
    fn a_watched_machine_is_found_by_host_name_or_dns_label() {
        let peers = parse_peers(&status());
        assert_eq!(find(&peers, "hieren's macbook pro").map(|p| p.dns.as_str()), Some("hienlh-mbp"));
        assert_eq!(find(&peers, "HIENLH-MBP").map(|p| p.host.as_str()), Some("Hieren's MacBook Pro"));
        assert!(find(&peers, "nas").is_none());
    }

    #[test]
    fn tailscale_not_running_here_is_a_reason_not_an_offline_peer() {
        assert_eq!(backend_problem(&json!({"BackendState": "Running"})), None);
        assert_eq!(backend_problem(&json!({})), None);
        assert_eq!(backend_problem(&json!({"BackendState": "Stopped"})).as_deref(), Some("Tailscale on this machine is not running (Stopped)"));
        assert_eq!(backend_problem(&json!({"BackendState": "NeedsLogin"})).as_deref(), Some("Tailscale on this machine is not running (NeedsLogin)"));
    }

    #[test]
    fn of_two_peers_with_one_name_the_online_or_latest_one_wins() {
        let peers = vec![
            Peer { host: "Mac".into(), dns: "mac".into(), online: false, last_seen_ms: Some(5) },
            Peer { host: "Mac".into(), dns: "mac-1".into(), online: true, last_seen_ms: None },
            Peer { host: "Mac".into(), dns: "mac-2".into(), online: false, last_seen_ms: Some(9) },
        ];
        assert_eq!(find(&peers, "mac").map(|p| p.dns.as_str()), Some("mac-1"), "online first");
        assert_eq!(find(&peers[..1], "mac").map(|p| p.dns.as_str()), Some("mac"));
        let offline = vec![peers[0].clone(), peers[2].clone()];
        assert_eq!(find(&offline, "MAC").map(|p| p.dns.as_str()), Some("mac-2"), "then the one seen last");
    }

    #[test]
    fn a_document_without_peers_is_an_empty_list() {
        assert!(parse_peers(&json!({"BackendState": "Stopped"})).is_empty());
        assert!(parse_peers(&json!({"Peer": null})).is_empty());
    }
}
