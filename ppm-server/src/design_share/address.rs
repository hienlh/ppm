use crate::{
    api,
    bootstrap::choices,
    network::{
        share_host::{not_applied_reason, share_host_runner, ShareHostRunner},
        supervisor_state::read_status,
    },
    Server,
};
use axum::extract::State;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

/// A review address that just came up may take this long to count as one of this machine's hosts.
const ADDRESS_CACHE_TTL: Duration = Duration::from_secs(5);

fn alive(value: &Value) -> bool {
    value
        .as_i64()
        .and_then(crate::platform::ProcessId::from_i64)
        .is_some_and(crate::platform::pid_exists)
}

fn pid_u32_alive(pid: Option<u32>) -> bool {
    pid.and_then(|p| crate::platform::ProcessId::from_i64(i64::from(p)))
        .is_some_and(crate::platform::pid_exists)
}

fn origin(value: &Value) -> Option<String> {
    origin_str(value.as_str()?)
}

fn origin_str(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw).ok()?;
    matches!(url.scheme(), "https" | "http").then(|| url.origin().ascii_serialization())
}

fn host_of_url(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    Some(match url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host,
    })
}

fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.is_empty())
}

fn ppm_tunnel_address(status: &Value, live_quick: Option<(&str, Option<u32>)>) -> Value {
    if alive(&status["supervisorPid"]) {
        let connected = status["tunnelPid"].is_null() || alive(&status["tunnelPid"]);
        let url = connected.then(|| origin(&status["shareUrl"])).flatten();
        let kind = if url.is_none() {
            "none"
        } else if status["tunnelMode"] == "named" {
            "named"
        } else {
            "quick"
        };
        return json!({"kind":kind,"url":url,"via":"ppm","warning":nonempty(&status["tunnelWarning"])});
    }
    if let Some((raw_url, pid)) = live_quick {
        if let Some(url) = origin_str(raw_url) {
            if pid_u32_alive(pid) {
                return json!({"kind":"quick","url":url,"via":"ppm","warning":Value::Null});
            }
        }
    }
    json!({"kind":"none","url":Value::Null,"via":"ppm","warning":Value::Null})
}

fn share_host_address(status: &Value, share: &Value) -> (Value, Option<String>) {
    let supervised = share_host_runner(status) != ShareHostRunner::None;
    let named = nonempty(&share["hostname"]).is_some()
        && (share["mode"] == "shared"
            || (share["mode"] == "named"
                && ["token", "accountID", "zoneID"]
                    .iter()
                    .all(|k| nonempty(&share[*k]).is_some())));
    let published = (share["enabled"] == true)
        .then(|| origin(&status["shareHostUrl"]))
        .flatten();
    let live =
        (supervised && alive(&status["shareHostPid"]) && alive(&status["shareHostTunnelPid"]))
            .then(|| origin(&status["shareHostUrl"]))
            .flatten();
    let mut warning = nonempty(&status["shareHostWarning"]);
    if live.is_none() {
        if let Some(why) = not_applied_reason(status) {
            warning = Some(why);
        } else if named && warning.is_none() {
            warning = Some("The review address is not connected right now. Links work again once it reconnects.");
        }
    }
    let url =
        live.or_else(|| named.then(|| format!("https://{}", share["hostname"].as_str().unwrap())));
    let kind = if url.is_none() {
        "none"
    } else if named {
        "named"
    } else {
        "quick"
    };
    (
        json!({"kind":kind,"url":url,"warning":warning,"via":"share-host"}),
        published,
    )
}

fn resolve_addresses(
    status: &Value,
    share: &Value,
    live_quick: Option<(&str, Option<u32>)>,
) -> (Value, Vec<String>) {
    let ppm = ppm_tunnel_address(status, live_quick);
    let (share_addr, published) = share_host_address(status, share);
    let mut hosts = Vec::new();
    let mut push = |u: Option<&str>| {
        if let Some(h) = u.and_then(host_of_url) {
            if !hosts.contains(&h) {
                hosts.push(h);
            }
        }
    };
    push(ppm["url"].as_str());
    if share["enabled"] == true {
        push(share_addr["url"].as_str());
        push(published.as_deref());
        (share_addr, hosts)
    } else {
        (ppm, hosts)
    }
}

fn hosts_cache() -> &'static Mutex<HashMap<PathBuf, (Instant, Vec<String>)>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (Instant, Vec<String>)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn update_hosts_cache(home: &Path, hosts: Vec<String>) {
    let mut cache = hosts_cache().lock().unwrap_or_else(|e| e.into_inner());
    cache.insert(home.to_path_buf(), (Instant::now(), hosts));
}

/// The public hostnames (`host[:port]`, lower-cased) whose tunnels end on this machine
/// (`getForwardedShareHosts`), cached for 5 seconds and refreshed on `GET /api/design-shares/address`.
pub(crate) fn cached_forwarded_hosts(s: &Server) -> Vec<String> {
    let home = (*s.home).clone();
    {
        let cache = hosts_cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, hosts)) = cache.get(&home) {
            if at.elapsed() < ADDRESS_CACHE_TTL {
                return hosts.clone();
            }
        }
    }
    let status = read_status(&home);
    let share = crate::storage::open_known(&s.home, Some(s.db_id))
        .ok()
        .and_then(|db| choices::read(&db, "share_host").ok())
        .unwrap_or(Value::Null);
    let live_url = s.network.tunnel_service.get_tunnel_url(&s.home);
    let live_pid = s.network.tunnel_service.get_tunnel_pid();
    let (_, hosts) = resolve_addresses(
        &status,
        &share,
        live_url.as_deref().map(|u| (u, live_pid)),
    );
    update_hosts_cache(&home, hosts.clone());
    hosts
}

pub(crate) async fn get(State(s): State<Server>) -> api::Reply {
    let home = (*s.home).clone();
    let live_url = s.network.tunnel_service.get_tunnel_url(&s.home);
    let live_pid = s.network.tunnel_service.get_tunnel_pid();
    api::db(s, move |db| {
        let status = read_status(&home);
        let share = choices::read(db, "share_host")?;
        let (mut result, hosts) = resolve_addresses(
            &status,
            &share,
            live_url.as_deref().map(|u| (u, live_pid)),
        );
        update_hosts_cache(&home, hosts);
        result["enabled"] = json!(choices::read(db, "tunnel")?["enabled"]
            .as_bool()
            .unwrap_or(true));
        result["authEnabled"] = json!(choices::read(db, "auth")?["enabled"]
            .as_bool()
            .unwrap_or(true));
        Ok(api::ok(result))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupervised_live_quick_tunnel_is_reported_and_included_in_forwarded_hosts() {
        let pid = std::process::id();
        let (addr, hosts) = resolve_addresses(
            &Value::Null,
            &json!({"enabled": false}),
            Some(("https://demo-quick.trycloudflare.com", Some(pid))),
        );
        assert_eq!(addr["kind"], "quick");
        assert_eq!(addr["url"], "https://demo-quick.trycloudflare.com");
        assert_eq!(addr["via"], "ppm");
        assert_eq!(hosts, vec!["demo-quick.trycloudflare.com"]);
    }

    #[test]
    fn share_host_enabled_keeps_both_ppm_and_share_hosts_in_forwarded_list() {
        let pid = std::process::id();
        let status = json!({
            "supervisorPid": pid,
            "tunnelPid": pid,
            "tunnelMode": "named",
            "shareUrl": "https://ppm.example.com",
            "shareHostPid": pid,
            "shareHostTunnelPid": pid,
            "shareHostUrl": "https://review.example.com",
            "capabilities": ["retunnel", "reshare"]
        });
        let share = json!({
            "enabled": true,
            "mode": "shared",
            "hostname": "review.example.com"
        });
        let (addr, hosts) = resolve_addresses(&status, &share, None);
        assert_eq!(addr["via"], "share-host");
        assert_eq!(addr["url"], "https://review.example.com");
        assert_eq!(hosts, vec!["ppm.example.com", "review.example.com"]);
    }

    #[test]
    fn a_share_host_this_server_runs_itself_is_the_review_address() {
        let pid = std::process::id();
        let share = json!({"enabled": true, "mode": "shared", "hostname": "review.example.com"});
        let up = json!({
            "shareHostOwnerPid": pid,
            "shareHostPid": pid,
            "shareHostTunnelPid": pid,
            "shareHostUrl": "https://review.example.com"
        });
        let (addr, hosts) = resolve_addresses(&up, &share, None);
        assert_eq!(addr, json!({"kind": "named", "url": "https://review.example.com", "warning": null, "via": "share-host"}));
        assert_eq!(hosts, vec!["review.example.com"]);

        let reconnecting = json!({"shareHostOwnerPid": pid, "shareHostPid": pid});
        let (addr, _) = resolve_addresses(&reconnecting, &share, None);
        assert_eq!(addr["warning"], "The review address is not connected right now. Links work again once it reconnects.");

        let (addr, _) = resolve_addresses(&json!({"shareHostBlocked": "another server runs it"}), &share, None);
        assert_eq!(addr["warning"], "another server runs it");
    }
}
