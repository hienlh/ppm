//! Server discovery and token-free HMAC identity proof (`b22b8718:src/cli/utils/server-discovery.ts`).

use super::http_loopback::{self, parse_loopback_url, LoopbackTarget};
use crate::ops::{
    cli_hello::{hello_proof_matches, new_hello_nonce},
    endpoint_file::{db_basename, read_server_endpoints, ServerEndpoint},
};
use serde_json::Value;
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Discovery {
    Server(ServerEndpoint),
    None,
    Refused(String),
}

pub struct DiscoveryInput<'a> {
    pub db_file: &'a str,
    pub profile: Option<&'a str>,
    /// The token the CLI will send, and so the key the server's hello proof must be signed with.
    pub token: &'a str,
    /// `token` is an AI chat's own (`chat_cli_token`): the hello names it so the server signs with that token.
    pub chat: bool,
    /// The database's configured port, probed when no endpoint file names a server; 0 when it was not read (a chat's
    /// CLI never opens the database), and then nothing is probed.
    pub config_port: u16,
    /// `--instance`: must match or refuse.
    pub strict_instance: Option<&'a str>,
    /// `PPM_INSTANCE_ID`: preferred tie-breaker when several servers share `db_file`.
    pub preferred_instance: Option<&'a str>,
    pub dir: &'a Path,
    pub supervisor_status: Option<Value>,
}

fn matches_instance(e: &ServerEndpoint, id: &str) -> bool {
    e.instance_id == id || e.pid.to_string() == id
}

fn pid_list(live: &[&ServerEndpoint]) -> String {
    if live.is_empty() {
        return String::new();
    }
    let pids: Vec<String> = live.iter().map(|e| e.pid.to_string()).collect();
    format!(" (running: pids {})", pids.join(", "))
}

fn hello_target(e: &ServerEndpoint, main: &LoopbackTarget) -> LoopbackTarget {
    match e.hello_port {
        Some(hp) if hp > 0 && hp != main.port => LoopbackTarget {
            connect_host: main.connect_host.clone(),
            url_host: main.url_host.clone(),
            port: hp,
            base_url: format!("http://{}:{hp}", main.url_host),
        },
        _ => main.clone(),
    }
}

async fn endpoint_unreachable(e: &ServerEndpoint) -> bool {
    let Some(main) = parse_loopback_url(&e.base_url) else {
        return false;
    };
    let target = hello_target(e, &main);
    !http_loopback::port_answers(&target.connect_host, target.port).await
}

enum IdentityCheck {
    Proven,
    Unproven,
    Unreachable,
}

async fn prove_identity(
    main: &LoopbackTarget,
    e: &ServerEndpoint,
    input: &DiscoveryInput<'_>,
) -> IdentityCheck {
    let nonce = new_hello_nonce();
    let target = hello_target(e, main);
    let path = if input.chat {
        format!("/api/cli/hello?nonce={nonce}&chat={}", crate::chat_cli_token::hello_id(input.token))
    } else {
        format!("/api/cli/hello?nonce={nonce}")
    };
    match http_loopback::request(&target, "GET", &path, &[], None, Duration::from_secs(5)).await {
        Ok(reply) => {
            if !(200..300).contains(&reply.status) {
                return IdentityCheck::Unproven;
            }
            let Ok(json) = serde_json::from_slice::<Value>(&reply.body) else {
                return IdentityCheck::Unproven;
            };
            if json["ok"] != true {
                return IdentityCheck::Unproven;
            }
            let d = &json["data"];
            let expected_db = db_basename(input.db_file);
            if d["instanceId"].as_str() != Some(e.instance_id.as_str())
                || d["dbFile"].as_str() != Some(expected_db)
            {
                return IdentityCheck::Unproven;
            }
            let Some(proof) = d["proof"].as_str() else {
                return IdentityCheck::Unproven;
            };
            if hello_proof_matches(input.token, &nonce, &e.instance_id, main.port, proof) {
                IdentityCheck::Proven
            } else {
                IdentityCheck::Unproven
            }
        }
        Err(_) => {
            if endpoint_unreachable(e).await {
                IdentityCheck::Unreachable
            } else {
                IdentityCheck::Unproven
            }
        }
    }
}

async fn provably_free(input: &DiscoveryInput<'_>, db: &str) -> Discovery {
    if let Some(status) = input.supervisor_status.as_ref() {
        let sup_pid = status["supervisorPid"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok());
        let status_profile = status["profile"]
            .as_str()
            .filter(|s| !s.is_empty());
        if let Some(pid) = sup_pid {
            if crate::supervisor::is_pid_running(pid) && status_profile == input.profile {
                return Discovery::Refused(format!(
                    "A supervised PPM (pid {pid}) is running on {db} but has not published where to reach it — it may be restarting, or an older version. Try again, or restart it."
                ));
            }
        }
    }
    if input.config_port > 0 && http_loopback::port_answers("127.0.0.1", input.config_port).await {
        return Discovery::Refused(format!(
            "Something is listening on port {} ({db}'s configured port) but no PPM there said it holds {db}. Stop it, or restart PPM, then try again.",
            input.config_port
        ));
    }
    Discovery::None
}

enum Step {
    Done(Discovery),
    Stale,
}

fn drop_stale(file: &Path, stale: &mut HashSet<PathBuf>) -> Step {
    stale.insert(file.to_path_buf());
    let _ = fs::remove_file(file);
    Step::Stale
}

async fn discover_once(input: &DiscoveryInput<'_>, stale: &mut HashSet<PathBuf>) -> Step {
    let db = db_basename(input.db_file);
    let files: Vec<_> = read_server_endpoints(input.db_file, input.dir)
        .into_iter()
        .filter(|e| e.alive && !stale.contains(&e.file))
        .collect();
    let live: Vec<&ServerEndpoint> = files.iter().map(|f| &f.endpoint).collect();

    let mut pick_idx: Option<usize> = None;
    if let Some(strict) = input.strict_instance {
        pick_idx = live.iter().position(|e| matches_instance(e, strict));
        if pick_idx.is_none() {
            return Step::Done(Discovery::Refused(format!(
                "No running PPM on {db} is instance {strict}{}",
                pid_list(&live)
            )));
        }
    } else if let Some(pref) = input.preferred_instance {
        pick_idx = live.iter().position(|e| matches_instance(e, pref));
    }

    if pick_idx.is_none() && live.len() > 1 {
        for f in &files {
            if endpoint_unreachable(&f.endpoint).await {
                return drop_stale(&f.file, stale);
            }
        }
        return Step::Done(Discovery::Refused(format!(
            "{} PPM servers share {db}{}. Pick one with `ppm --instance <pid> …`.",
            live.len(),
            pid_list(&live)
        )));
    }

    let idx = match pick_idx.or_else(|| (!files.is_empty()).then_some(0)) {
        Some(i) => i,
        None => return Step::Done(provably_free(input, db).await),
    };
    let entry = &files[idx];
    let pick = &entry.endpoint;
    let Some(main) = parse_loopback_url(&pick.base_url) else {
        return Step::Done(Discovery::Refused(format!(
            "The PPM on {db} (pid {}) is not on a loopback address ({})",
            pick.pid, pick.base_url
        )));
    };

    match prove_identity(&main, pick, input).await {
        IdentityCheck::Unreachable => drop_stale(&entry.file, stale),
        IdentityCheck::Proven => {
            let mut ep = pick.clone();
            ep.base_url = main.base_url;
            Step::Done(Discovery::Server(ep))
        }
        IdentityCheck::Unproven if input.chat => Step::Done(Discovery::Refused(format!(
            "The server at {} (pid {}) did not prove it holds this chat's PPM token, so nothing was sent to it. The chat \
             may have been deleted, or PPM restarted after it started.",
            main.base_url, pick.pid
        ))),
        IdentityCheck::Unproven => Step::Done(Discovery::Refused(format!(
            "The server at {} (pid {}) did not prove it holds {db}'s token, so nothing was sent to it",
            main.base_url, pick.pid
        ))),
    }
}

/// Discovers and verifies the running PPM server for `input.db_file`, or proves the database is
/// free (`Discovery::None`), or refuses (`Discovery::Refused`).
pub async fn discover_server(input: &DiscoveryInput<'_>) -> Discovery {
    let mut stale = HashSet::new();
    loop {
        match discover_once(input, &mut stale).await {
            Step::Done(d) => return d,
            Step::Stale => continue,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::endpoint_file::{publish_server_endpoint_for_pid, PublishEndpointInfo};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn provably_free_refuses_occupied_config_port_and_live_supervisor() {
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let occupied = listener.local_addr().unwrap().port();

        // 1. Occupied config port with no endpoint file -> Refused
        let d1 = discover_server(&DiscoveryInput {
            db_file: "ppm-rs.db",
            profile: None,
            token: "tok",
            chat: false,
            config_port: occupied,
            strict_instance: None,
            preferred_instance: None,
            dir: dir.path(),
            supervisor_status: None,
        })
        .await;
        assert!(matches!(d1, Discovery::Refused(ref m) if m.contains("Something is listening on port")));

        drop(listener);
        // Cases 2 and 3 ask about a port nothing listens on. A freed port can be given to another test binding port 0
        // before discovery probes it (a full run saw exactly that: "Something is listening on port …"); that answer is
        // about the other test, so such a case is asked again on another freed port, at most five times.
        let on_a_closed_port = |supervisor_status: Option<serde_json::Value>| {
            let dir = dir.path().to_path_buf();
            async move {
                let mut answer = None;
                for _ in 0..5 {
                    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
                    let port = probe.local_addr().unwrap().port();
                    drop(probe);
                    let d = discover_server(&DiscoveryInput {
                        db_file: "ppm-rs.db",
                        profile: None,
                        token: "tok",
                        chat: false,
                        config_port: port,
                        strict_instance: None,
                        preferred_instance: None,
                        dir: &dir,
                        supervisor_status: supervisor_status.clone(),
                    })
                    .await;
                    let taken = matches!(d, Discovery::Refused(ref m) if m.contains("Something is listening on port"));
                    answer = Some(d);
                    if !taken {
                        break;
                    }
                }
                answer.unwrap()
            }
        };

        // 2. Free port, live supervisor pid (self) matching profile -> Refused
        let d2 = on_a_closed_port(Some(serde_json::json!({ "supervisorPid": std::process::id() }))).await;
        assert!(matches!(d2, Discovery::Refused(ref m) if m.contains("A supervised PPM")), "{d2:?}");

        // 3. Free port, no supervisor -> None
        let d3 = on_a_closed_port(None).await;
        assert_eq!(d3, Discovery::None);
    }

    #[tokio::test]
    async fn non_loopback_endpoint_is_refused_before_any_request() {
        let dir = tempfile::tempdir().unwrap();
        let _guard = publish_server_endpoint_for_pid(
            dir.path(),
            std::process::id(),
            &PublishEndpointInfo {
                port: 8303,
                host: "192.168.1.99",
                db_file: "ppm-rs.db",
                version: "0.26.48",
                instance_id: "inst-lan",
                hello_port: None,
            },
        )
        .unwrap();
        let d = discover_server(&DiscoveryInput {
            db_file: "ppm-rs.db",
            profile: None,
            token: "tok",
            chat: false,
            config_port: 8303,
            strict_instance: None,
            preferred_instance: None,
            dir: dir.path(),
            supervisor_status: None,
        })
        .await;
        assert!(matches!(d, Discovery::Refused(ref m) if m.contains("not on a loopback address")));
    }

    #[tokio::test]
    async fn stale_unreachable_endpoint_is_removed_and_falls_through_to_none() {
        let dir = tempfile::tempdir().unwrap();
        let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_port = probe.local_addr().unwrap().port();
        drop(probe);

        let guard = publish_server_endpoint_for_pid(
            dir.path(),
            std::process::id(),
            &PublishEndpointInfo {
                port: closed_port,
                host: "127.0.0.1",
                db_file: "ppm-rs.db",
                version: "0.26.48",
                instance_id: "stale-inst",
                hello_port: None,
            },
        )
        .unwrap();
        let ep_path = guard.path().unwrap().to_path_buf();
        // Prevent guard drop from double-removing after discovery cleans it.
        std::mem::forget(guard);

        let d = discover_server(&DiscoveryInput {
            db_file: "ppm-rs.db",
            profile: None,
            token: "tok",
            chat: false,
            config_port: closed_port,
            strict_instance: None,
            preferred_instance: None,
            dir: dir.path(),
            supervisor_status: None,
        })
        .await;
        assert_eq!(d, Discovery::None);
        assert!(!ep_path.exists(), "unreachable stale endpoint file must be unlinked");
    }
}
