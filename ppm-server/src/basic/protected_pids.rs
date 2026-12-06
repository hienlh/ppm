//! Which pids the kill guard must never end (`resolveProtectedPids` in `ppm-protected-pids.ts`): this server, its
//! supervisor (or plain parent), the edge forwarder, the app share tunnel, the share host's worker and connector,
//! and every per-port preview tunnel this server spawned.
//!
//! `status.json` is unvalidated disk state, so every candidate is dropped unless it is alive right now, and a
//! cloudflared candidate must also carry the cloudflared image name. A dead or recycled `supervisorPid` counts as
//! absent and the real parent is protected instead.

use serde_json::Value;
use std::collections::HashSet;

pub(crate) struct ProtectedPids {
    /// Everything the kill guard refuses outright.
    pub(crate) pids: HashSet<i64>,
    /// PPM's own roots: this server and its supervisor/parent. Seeds of the `ppm` ownership walk.
    pub(crate) roots: HashSet<i64>,
}

pub(crate) struct Input<'a> {
    pub(crate) status: &'a Value,
    pub(crate) self_pid: i64,
    /// The parent to fall back on; 0 when the caller found none it trusts.
    pub(crate) parent_pid: i64,
    /// Cloudflared pids this server spawned itself (per-port preview tunnels).
    pub(crate) port_tunnel_pids: &'a [i64],
    pub(crate) is_alive: &'a dyn Fn(i64) -> bool,
    /// Lowercased, extension-free image name of a live pid.
    pub(crate) name_of: &'a dyn Fn(i64) -> Option<String>,
}

/// Images a supervisor or edge forwarder can run as in the reference (the Bun runtime, Node, the compiled `ppm`), and
/// `ppm-server`: the Rust supervisor and edge are this same binary. A live pid with any other image is a recycled
/// `status.json` entry, not PPM.
const PPM_IMAGE_NAMES: [&str; 4] = ["bun", "node", "ppm", "ppm-server"];

fn pid_of(v: Option<&Value>) -> Option<i64> {
    v.and_then(Value::as_i64).filter(|p| *p > 0)
}

pub(crate) fn resolve_protected_pids(input: &Input) -> ProtectedPids {
    let own_image = (input.name_of)(input.self_pid);
    let is_ppm_image = |pid: i64| {
        (input.is_alive)(pid)
            && (input.name_of)(pid)
                .is_some_and(|n| PPM_IMAGE_NAMES.contains(&n.as_str()) || own_image.as_deref() == Some(n.as_str()))
    };
    let is_cloudflared = |pid: i64| (input.is_alive)(pid) && (input.name_of)(pid).as_deref() == Some("cloudflared");

    let mut roots = HashSet::from([input.self_pid]);
    match pid_of(input.status.get("supervisorPid")) {
        Some(sup) if is_ppm_image(sup) => {
            roots.insert(sup);
        }
        _ if input.parent_pid > 0 && (input.is_alive)(input.parent_pid) => {
            roots.insert(input.parent_pid);
        }
        _ => {}
    }

    let mut pids = roots.clone();
    for key in ["edgePid", "shareHostPid"] {
        if let Some(pid) = pid_of(input.status.get(key)).filter(|p| is_ppm_image(*p)) {
            pids.insert(pid);
        }
    }
    for key in ["tunnelPid", "shareHostTunnelPid"] {
        if let Some(pid) = pid_of(input.status.get(key)).filter(|p| is_cloudflared(*p)) {
            pids.insert(pid);
        }
    }
    for pid in input.port_tunnel_pids {
        if *pid > 0 && is_cloudflared(*pid) {
            pids.insert(*pid);
        }
    }
    ProtectedPids { pids, roots }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;

    // 600 = a live bun (a real supervisor), 700 = a live ppm binary (a real edge), 500 = notepad (recycled pid).
    fn resolve(status: Value, port_tunnels: &[i64]) -> ProtectedPids {
        let alive: HashSet<i64> = HashSet::from([100, 200, 300, 400, 500, 600, 700]);
        let names: HashMap<i64, &str> =
            HashMap::from([(300, "cloudflared"), (400, "cloudflared"), (500, "notepad"), (600, "bun"), (700, "ppm")]);
        resolve_protected_pids(&Input {
            status: &status,
            self_pid: 100,
            parent_pid: 200,
            port_tunnel_pids: port_tunnels,
            is_alive: &|p| alive.contains(&p),
            name_of: &|p| names.get(&p).map(|n| n.to_string()),
        })
    }

    fn sorted(set: &HashSet<i64>) -> Vec<i64> {
        let mut v: Vec<i64> = set.iter().copied().collect();
        v.sort();
        v
    }

    #[test]
    fn no_status_json_protects_self_and_live_parent() {
        let r = resolve(json!({}), &[]);
        assert_eq!(sorted(&r.pids), vec![100, 200]);
        assert_eq!(sorted(&r.roots), vec![100, 200]);
    }

    #[test]
    fn a_live_supervisor_running_a_ppm_image_replaces_the_plain_parent_as_a_root() {
        let r = resolve(json!({"supervisorPid": 600}), &[]);
        assert_eq!(sorted(&r.roots), vec![100, 600]);
        assert!(!r.pids.contains(&200));
    }

    #[test]
    fn a_dead_or_recycled_supervisor_pid_counts_as_absent() {
        for stale in [999, 500] {
            let r = resolve(json!({ "supervisorPid": stale }), &[]);
            assert!(!r.pids.contains(&stale));
            assert!(r.pids.contains(&200));
        }
    }

    #[test]
    fn edge_pid_is_protected_only_while_alive_and_running_a_ppm_image() {
        assert!(resolve(json!({"edgePid": 700}), &[]).pids.contains(&700));
        assert!(!resolve(json!({"edgePid": 500}), &[]).pids.contains(&500));
        assert!(!resolve(json!({"edgePid": 777}), &[]).pids.contains(&777));
    }

    #[test]
    fn tunnel_pid_must_be_alive_and_carry_the_cloudflared_image() {
        assert!(resolve(json!({"tunnelPid": 300}), &[]).pids.contains(&300));
        assert!(!resolve(json!({"tunnelPid": 500}), &[]).pids.contains(&500));
        assert!(!resolve(json!({"tunnelPid": 888}), &[]).pids.contains(&888));
    }

    #[test]
    fn the_share_hosts_worker_and_connector_follow_the_same_image_rules() {
        let r = resolve(json!({"shareHostPid": 700, "shareHostTunnelPid": 300}), &[]);
        assert!(r.pids.contains(&700) && r.pids.contains(&300));
        assert_eq!(sorted(&r.roots), vec![100, 200]);
        let swapped = resolve(json!({"shareHostPid": 300, "shareHostTunnelPid": 700}), &[]);
        assert!(!swapped.pids.contains(&300) && !swapped.pids.contains(&700));
    }

    #[test]
    fn per_port_preview_tunnels_are_protected_under_the_cloudflared_rule() {
        let r = resolve(json!({}), &[400, 500, 0, 999]);
        assert!(r.pids.contains(&400));
        assert!(!r.pids.contains(&500));
        assert!(!r.pids.contains(&999));
    }

    #[test]
    fn garbage_status_values_are_ignored() {
        let r = resolve(json!({"supervisorPid": "200", "edgePid": -1, "tunnelPid": 1.5}), &[]);
        assert_eq!(sorted(&r.pids), vec![100, 200]);
    }

    #[test]
    fn roots_never_contain_the_tunnel_or_edge() {
        let r = resolve(json!({"edgePid": 700, "tunnelPid": 300}), &[]);
        assert_eq!(sorted(&r.roots), vec![100, 200]);
        assert_eq!(sorted(&r.pids), vec![100, 200, 300, 700]);
    }

    #[test]
    fn this_servers_own_image_counts_as_a_ppm_image() {
        // The Rust supervisor and edge are this same binary, which is none of bun / node / ppm when it runs as
        // `ppm-server`: 650 is a live process of the server's own image, 500 is not.
        let alive: HashSet<i64> = HashSet::from([100, 500, 650]);
        let names: HashMap<i64, &str> = HashMap::from([(100, "ppm-server"), (500, "notepad"), (650, "ppm-server")]);
        let status = json!({"supervisorPid": 650, "edgePid": 500});
        let r = resolve_protected_pids(&Input {
            status: &status,
            self_pid: 100,
            parent_pid: 0,
            port_tunnel_pids: &[],
            is_alive: &|p| alive.contains(&p),
            name_of: &|p| names.get(&p).map(|n| n.to_string()),
        });
        assert_eq!(sorted(&r.roots), vec![100, 650]);
        assert!(!r.pids.contains(&500));
    }
}
