//! Who may connect at all, decided before TLS: only another device of the machine owner's own
//! Tailscale account. Loopback, LAN addresses, the machine's own Tailscale addresses, tagged
//! devices and other people's devices are all refused.

use crate::tailscale_api::{SelfInfo, WhoIs};
use std::net::IpAddr;

#[derive(Debug, PartialEq, Eq)]
pub enum PeerVerdict {
    Allow,
    Refuse(&'static str),
}

/// Tailscale's address ranges: 100.64.0.0/10 and fd7a:115c:a1e0::/48.
pub fn is_tailscale_address(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            o[0] == 100 && (o[1] & 0xC0) == 0x40
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0
        }
    }
}

/// First check, on the bare address: no `whois` round trip for an obviously wrong source.
pub fn precheck(peer: &IpAddr, me: &SelfInfo) -> PeerVerdict {
    if peer.is_loopback() {
        return PeerVerdict::Refuse("loopback");
    }
    if !is_tailscale_address(peer) {
        return PeerVerdict::Refuse("not a Tailscale address");
    }
    if me.addresses.contains(peer) {
        return PeerVerdict::Refuse("this machine itself");
    }
    PeerVerdict::Allow
}

/// Second check, on what tailscaled says about the peer.
pub fn verdict(who: &WhoIs, me: &SelfInfo) -> PeerVerdict {
    if who.node_id == me.node_id {
        return PeerVerdict::Refuse("this machine itself");
    }
    if who.tagged {
        return PeerVerdict::Refuse("tagged device");
    }
    if who.user_id != me.owner_user_id {
        return PeerVerdict::Refuse("another Tailscale account");
    }
    PeerVerdict::Allow
}

#[cfg(test)]
mod tests {
    use super::*;

    fn me() -> SelfInfo {
        SelfInfo {
            node_id: "nSELF".into(),
            owner_user_id: 42,
            owner_login: "owner@example.com".into(),
            dns_name: "hien-pc.tail.ts.net".into(),
            addresses: vec!["100.70.1.2".parse().unwrap(), "fd7a:115c:a1e0::1".parse().unwrap()],
            cert_domains: vec![],
            running: true,
        }
    }

    fn who(node: &str, user: u64, tagged: bool) -> WhoIs {
        WhoIs { node_id: node.into(), node_name: "phone".into(), user_id: user, login: "x".into(), tagged }
    }

    #[test]
    fn address_ranges() {
        assert!(is_tailscale_address(&"100.64.0.1".parse().unwrap()));
        assert!(is_tailscale_address(&"100.127.255.255".parse().unwrap()));
        assert!(!is_tailscale_address(&"100.128.0.1".parse().unwrap()));
        assert!(!is_tailscale_address(&"192.168.1.5".parse().unwrap()));
        assert!(is_tailscale_address(&"fd7a:115c:a1e0:ab12::1".parse().unwrap()));
    }

    #[test]
    fn precheck_refuses_loopback_lan_and_self() {
        let me = me();
        assert_eq!(precheck(&"127.0.0.1".parse().unwrap(), &me), PeerVerdict::Refuse("loopback"));
        assert_eq!(precheck(&"::1".parse().unwrap(), &me), PeerVerdict::Refuse("loopback"));
        assert!(matches!(precheck(&"192.168.98.96".parse().unwrap(), &me), PeerVerdict::Refuse(_)));
        assert_eq!(precheck(&"100.70.1.2".parse().unwrap(), &me), PeerVerdict::Refuse("this machine itself"));
        assert_eq!(precheck(&"100.98.81.35".parse().unwrap(), &me), PeerVerdict::Allow);
    }

    #[test]
    fn whois_must_be_the_owner_on_another_untagged_device() {
        let me = me();
        assert_eq!(verdict(&who("nPHONE", 42, false), &me), PeerVerdict::Allow);
        assert!(matches!(verdict(&who("nPHONE", 7, false), &me), PeerVerdict::Refuse(_)));
        assert!(matches!(verdict(&who("nSERVER", 42, true), &me), PeerVerdict::Refuse(_)));
        assert!(matches!(verdict(&who("nSELF", 42, false), &me), PeerVerdict::Refuse(_)));
    }
}
