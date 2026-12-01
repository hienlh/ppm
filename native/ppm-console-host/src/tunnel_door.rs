//! The rules of the tunnel door's HTTP front (security design D19.3), apart from the Windows
//! listener so they are tested anywhere: which `Host` it answers, who may frame its page, how the
//! page learns which door it is on, and how much one Internet address may try.

use crate::http::{RequestHead, PAGE_CSP};
use std::collections::HashMap;
use std::net::IpAddr;

/// The name the page reads to know its door (and so which byte goes into the transcript hash):
/// `<meta name="ppm-console-door" content="tunnel">`. The service writes it; the viewer never
/// guesses its door from the address.
pub const DOOR_META: &str = "ppm-console-door";

/// Extra response headers on the tunnel door: the hostname is HTTPS-only at Cloudflare's edge.
pub const DOOR_HEADERS: &str = "Strict-Transport-Security: max-age=31536000\r\n";

/// The viewer page's policy, framed only by PPM's own origins on this door; none listed, no one.
pub fn door_csp(ppm_origins: &[String]) -> String {
    let ancestors = if ppm_origins.is_empty() { "'none'".to_string() } else { ppm_origins.join(" ") };
    let base = PAGE_CSP.strip_suffix("frame-ancestors https:").expect("the page policy ends with its frame-ancestors");
    format!("{base}frame-ancestors {ancestors}")
}

/// `Host` must be exactly the door's hostname (Cloudflare passes it through), before anything else:
/// a second hostname pointed at the same tunnel gets nothing.
pub fn host_matches(head: &RequestHead, hostname: &str) -> bool {
    match head.header("host") {
        Some(h) => {
            let h = h.strip_suffix(":443").unwrap_or(h);
            h.eq_ignore_ascii_case(hostname)
        }
        None => false,
    }
}

/// The viewer's address as Cloudflare saw it. Trusted only because the door takes connections
/// from the tunnel service's own process (checked by the listener before this is read).
pub fn client_ip(head: &RequestHead) -> Option<IpAddr> {
    head.header("cf-connecting-ip")?.parse().ok()
}

/// The page with the door's name written into its `<head>`, so the viewer knows its door from the
/// service and not from the address it was opened on.
pub fn with_door_name(html: &[u8], door: &str) -> Vec<u8> {
    let meta = format!("<meta name=\"{DOOR_META}\" content=\"{door}\">");
    let text = String::from_utf8_lossy(html);
    let lower = text.to_ascii_lowercase();
    let at = lower.find("<head").and_then(|i| lower[i..].find('>').map(|j| i + j + 1));
    match at {
        Some(i) => format!("{}{meta}{}", &text[..i], &text[i..]).into_bytes(),
        None => format!("{meta}{text}").into_bytes(),
    }
}

/// Connection attempts and failed sign-ins per address (IPv6 per /64). On the tunnel door these
/// are the only limits failures before sign-in reach: probing from the Internet only ever blocks
/// the prober, never the door (D19.3, T6).
pub struct IpLimiter {
    seen: HashMap<IpAddr, Entry>,
}

#[derive(Clone, Copy)]
struct Entry {
    window_start: u64,
    attempts: u32,
    failures: u32,
    blocked_until: u64,
    last: u64,
    /// Connections from this address open right now.
    open: u32,
}

/// Connections one address may open in a minute.
pub const ATTEMPTS_PER_MINUTE: u32 = 20;
/// Failed sign-ins before the address is held off for `BLOCK_MS`.
pub const FAILURES_BEFORE_BLOCK: u32 = 5;
pub const BLOCK_MS: u64 = 15 * 60 * 1000;
/// Connections one address may hold open at once, out of the door's eight: one address can never
/// take every slot and keep the owner out.
pub const OPEN_PER_ADDRESS: u32 = 2;
/// Addresses remembered at once; the least recently seen goes first.
const MAX_TRACKED: usize = 4096;

impl Default for IpLimiter {
    fn default() -> Self {
        Self { seen: HashMap::new() }
    }
}

/// Whom a limit applies to: an IPv4 address, or an IPv6 address's /64, since one machine commonly
/// holds a whole /64 and could otherwise step around any per-address limit.
pub fn limit_key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => {
            let s = v6.segments();
            IpAddr::V6(std::net::Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
        }
    }
}

impl IpLimiter {
    /// Whether `ip` may open one more connection now.
    pub fn allow(&mut self, ip: IpAddr, now_ms: u64) -> bool {
        let ip = limit_key(ip);
        if !self.seen.contains_key(&ip) && self.seen.len() >= MAX_TRACKED {
            // An address with connections still open is never forgotten: its count must come back down.
            if let Some(oldest) = self.seen.iter().filter(|(_, e)| e.open == 0).min_by_key(|(_, e)| e.last).map(|(k, _)| *k) {
                self.seen.remove(&oldest);
            }
        }
        let e = self.seen.entry(ip).or_insert(Entry { window_start: now_ms, attempts: 0, failures: 0, blocked_until: 0, last: now_ms, open: 0 });
        e.last = now_ms;
        if now_ms < e.blocked_until {
            return false;
        }
        if now_ms.saturating_sub(e.window_start) >= 60_000 {
            e.window_start = now_ms;
            e.attempts = 0;
        }
        e.attempts += 1;
        e.attempts <= ATTEMPTS_PER_MINUTE
    }

    /// One more connection from `ip` stays open (call after `allow`); false when it holds its share.
    pub fn open(&mut self, ip: IpAddr) -> bool {
        match self.seen.get_mut(&limit_key(ip)) {
            Some(e) if e.open < OPEN_PER_ADDRESS => {
                e.open += 1;
                true
            }
            _ => false,
        }
    }

    /// A connection from `ip` that `open` let through has ended.
    pub fn close(&mut self, ip: IpAddr) {
        if let Some(e) = self.seen.get_mut(&limit_key(ip)) {
            e.open = e.open.saturating_sub(1);
        }
    }

    /// A sign-in from `ip` failed.
    pub fn failed(&mut self, ip: IpAddr, now_ms: u64) {
        let ip = limit_key(ip);
        if let Some(e) = self.seen.get_mut(&ip) {
            e.failures += 1;
            if e.failures >= FAILURES_BEFORE_BLOCK {
                e.blocked_until = now_ms + BLOCK_MS;
                e.failures = 0;
            }
        }
    }

    /// A sign-in from `ip` worked: its count of failures starts over.
    pub fn succeeded(&mut self, ip: IpAddr) {
        let ip = limit_key(ip);
        if let Some(e) = self.seen.get_mut(&ip) {
            e.failures = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::parse_head;

    fn head(raw: &str) -> RequestHead {
        parse_head(raw.as_bytes()).unwrap()
    }

    #[test]
    fn only_ppm_origins_may_frame_the_page() {
        let csp = door_csp(&["https://ppm.example.com".into(), "https://hien-pc.tail1234.ts.net:3212".into()]);
        assert!(csp.ends_with("frame-ancestors https://ppm.example.com https://hien-pc.tail1234.ts.net:3212"), "{csp}");
        assert!(csp.starts_with("default-src 'self';") && !csp.contains("frame-ancestors https:;"));
        assert!(door_csp(&[]).ends_with("frame-ancestors 'none'"));
    }

    #[test]
    fn the_host_must_be_the_doors_hostname() {
        assert!(host_matches(&head("GET / HTTP/1.1\r\nHost: console.example.com"), "console.example.com"));
        assert!(host_matches(&head("GET / HTTP/1.1\r\nHost: Console.Example.com:443"), "console.example.com"));
        assert!(!host_matches(&head("GET / HTTP/1.1\r\nHost: other.example.com"), "console.example.com"));
        assert!(!host_matches(&head("GET / HTTP/1.1\r\nHost: console.example.com.evil.net"), "console.example.com"));
        assert!(!host_matches(&head("GET / HTTP/1.1\r\nX: y"), "console.example.com"));
    }

    #[test]
    fn the_page_learns_its_door_from_the_service() {
        let html = b"<!doctype html><html><head><title>v</title></head><body></body></html>";
        let out = String::from_utf8(with_door_name(html, "tunnel")).unwrap();
        assert_eq!(out, "<!doctype html><html><head><meta name=\"ppm-console-door\" content=\"tunnel\"><title>v</title></head><body></body></html>");
        let attrs = String::from_utf8(with_door_name(b"<HEAD lang=\"en\">x", "tunnel")).unwrap();
        assert!(attrs.starts_with("<HEAD lang=\"en\"><meta name=\"ppm-console-door\""));
        assert!(String::from_utf8(with_door_name(b"x", "tunnel")).unwrap().starts_with("<meta"));
    }

    #[test]
    fn the_visitors_address_comes_from_cloudflare() {
        assert_eq!(client_ip(&head("GET / HTTP/1.1\r\nCF-Connecting-IP: 203.0.113.7")), Some("203.0.113.7".parse().unwrap()));
        assert_eq!(client_ip(&head("GET / HTTP/1.1\r\nCF-Connecting-IP: not an ip")), None);
        assert_eq!(client_ip(&head("GET / HTTP/1.1\r\nHost: x")), None);
    }

    #[test]
    fn one_address_is_limited_and_blocked_without_touching_another() {
        let (a, b): (IpAddr, IpAddr) = ("203.0.113.7".parse().unwrap(), "198.51.100.2".parse().unwrap());
        let mut l = IpLimiter::default();
        for _ in 0..ATTEMPTS_PER_MINUTE {
            assert!(l.allow(a, 1_000));
        }
        assert!(!l.allow(a, 2_000), "21st in a minute");
        assert!(l.allow(b, 2_000), "another address is untouched");
        assert!(l.allow(a, 61_000), "a new minute");
        for _ in 0..FAILURES_BEFORE_BLOCK {
            l.failed(a, 62_000);
        }
        assert!(!l.allow(a, 63_000), "blocked after repeated failed sign-ins");
        assert!(l.allow(a, 62_000 + BLOCK_MS + 1), "for a while only");
        l.allow(b, 70_000);
        l.failed(b, 70_000);
        l.succeeded(b);
        for _ in 0..FAILURES_BEFORE_BLOCK - 1 {
            l.failed(b, 70_000);
        }
        assert!(l.allow(b, 71_000), "a success started the count over");
    }

    #[test]
    fn an_ipv6_slash_64_counts_as_one_address() {
        let mut l = IpLimiter::default();
        let base: std::net::Ipv6Addr = "2001:db8:1:2::1".parse().unwrap();
        for i in 0..FAILURES_BEFORE_BLOCK as u16 {
            let s = base.segments();
            let ip = IpAddr::V6(std::net::Ipv6Addr::new(s[0], s[1], s[2], s[3], i, i, i, i + 1));
            l.allow(ip, 1_000);
            l.failed(ip, 1_000);
        }
        assert!(!l.allow("2001:db8:1:2:ffff::9".parse().unwrap(), 2_000), "another address in the same /64 is held off too");
        assert!(l.allow("2001:db8:1:3::1".parse().unwrap(), 2_000), "the next /64 is not");
        assert_eq!(limit_key("203.0.113.7".parse().unwrap()), "203.0.113.7".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn one_address_holds_at_most_its_share_of_open_connections() {
        let mut l = IpLimiter::default();
        let a: IpAddr = "203.0.113.7".parse().unwrap();
        for _ in 0..OPEN_PER_ADDRESS {
            assert!(l.allow(a, 1_000) && l.open(a));
        }
        assert!(l.allow(a, 1_000) && !l.open(a), "a third connection at once is refused");
        l.close(a);
        assert!(l.open(a), "one ended, so one more may open");
        let b: IpAddr = "2001:db8::1".parse().unwrap();
        assert!(!l.open(b), "open needs allow first");
    }
}