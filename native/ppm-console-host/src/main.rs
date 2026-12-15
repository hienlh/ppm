//! `ppm-console-host.exe`
//!
//! - `service`: what the Service Control Manager runs (install.ps1 registers exactly this).
//! - `worker <up-pipe> <down-pipe>`: started by the service inside the console session.
//! - `launched`: the service's run when the launcher (`ppm-console-host-launcher.exe`) starts it.
//! - `off`: ask the running service to stop (any signed-in user may).
//! - `status`: the service's `hello` and `status` answers from the control pipe (any signed-in user).
//! - `check`: read-only report for an admin shell: Tailscale state, certificate, config, expiry.
//! - `dev --state <dir> ...`: the protocol on a developer PC for end-to-end tests (no service, no SYSTEM).
//! - `enroll-code <direct|relay|tunnel> [https://ppm-address]`: from an elevated shell, ask the
//!   running service for one code, with a QR code of the enrollment link when its page is known
//!   (the address is for relay codes: the PPM page the link opens).
//! - `reopen <direct|relay|tunnel>`: from an elevated shell, clear a path's lockout.
//! - `passkeys`: from an elevated shell, list the enrolled passkeys (never their keys).
//! - `remove-passkey <short id>`: from an elevated shell, remove one and end the session it opened.

#[cfg(windows)]
fn main() {
    use ppm_console_host::config::{InstallPaths, SpikeConfig, CONTROL_PIPE};
    use ppm_console_host::expiry::{run_deadline, unix_now};
    use ppm_console_host::windows::{admin_pipe, dev_mode, pipes, service, tailscale_pipe, worker};

    let args: Vec<String> = std::env::args().collect();
    let code = match args.get(1).map(String::as_str) {
        Some("service") => match service::dispatch() {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("{e}\n`service` is only run by the Service Control Manager.");
                1
            }
        },
        Some("worker") if args.len() == 4 => worker::run(&args[2], &args[3]),
        // Started by the launcher from core\<version>\ (the SCM runs the launcher, not this).
        Some("launched") => service::run_launched(),
        // From an elevated shell: one enrollment code, printed once, never stored. The first line is
        // the JSON reply (the installer reads it); when the reply carries a link, its QR code follows,
        // so a phone at the machine can scan it instead of typing the code. `enroll-code relay
        // <https://ppm-address>` names the PPM page the link opens.
        Some("enroll-code") if matches!(args.get(2).map(String::as_str), Some("direct" | "relay" | "tunnel")) && args.len() <= 4 => {
            let mut req = serde_json::json!({"cmd": "enroll-code", "path": args[2]});
            if let Some(origin) = args.get(3) {
                req["ppmOrigin"] = origin.as_str().into();
            }
            match admin_pipe::request_json(admin_pipe::ADMIN_PIPE, &req) {
                Ok(reply) => {
                    println!("{reply}");
                    let link = serde_json::from_str::<serde_json::Value>(&reply).ok().and_then(|v| v["link"].as_str().map(str::to_string));
                    if let Some(qr) = link.as_deref().and_then(ppm_console_host::enroll_qr::qr_text) {
                        println!("{qr}");
                        println!("Scan this with the device to enroll it (works once, for 10 minutes).");
                    }
                    if reply.contains("\"ok\":true") { 0 } else { 1 }
                }
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            }
        }
        // From an elevated shell: `reopen` clears a path's lockout, a path turned off for the day
        // included.
        Some(cmd @ "reopen") if matches!(args.get(2).map(String::as_str), Some("direct" | "relay" | "tunnel")) => {
            match admin_pipe::request(admin_pipe::ADMIN_PIPE, cmd, &args[2]) {
                Ok(reply) => {
                    println!("{reply}");
                    if reply.contains("\"ok\":true") { 0 } else { 1 }
                }
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            }
        }
        // From an elevated shell: the passkey list, or one passkey removed by its short id.
        Some(cmd @ ("passkeys" | "remove-passkey")) => {
            let req = match (cmd, args.get(2)) {
                ("passkeys", None) => Some(serde_json::json!({"cmd": "list-passkeys"})),
                ("remove-passkey", Some(id)) => Some(serde_json::json!({"cmd": "remove-passkey", "id": id})),
                _ => None,
            };
            match req.map(|r| admin_pipe::request_json(admin_pipe::ADMIN_PIPE, &r)) {
                Some(Ok(reply)) => {
                    println!("{reply}");
                    if reply.contains("\"ok\":true") { 0 } else { 1 }
                }
                Some(Err(e)) => {
                    eprintln!("{e}");
                    1
                }
                None => {
                    eprintln!("usage: ppm-console-host passkeys | remove-passkey <short id>");
                    2
                }
            }
        }
        Some("bind-ppm-owner") if args.len() == 4 && args[3] == "--all-passkeys" => {
            let req = serde_json::json!({"cmd":"bind-ppm-owner", "publicKey":args[2], "allPasskeys":true});
            match admin_pipe::request_json(admin_pipe::ADMIN_PIPE, &req) {
                Ok(reply) => { println!("{reply}"); if reply.contains("\"ok\":true") { 0 } else { 1 } }
                Err(e) => { eprintln!("{e}"); 1 }
            }
        }
        Some("clear-ppm-owner") if args.len() == 2 => {
            match admin_pipe::request_json(admin_pipe::ADMIN_PIPE, &serde_json::json!({"cmd":"clear-ppm-owner"})) {
                Ok(reply) => { println!("{reply}"); if reply.contains("\"ok\":true") { 0 } else { 1 } }
                Err(e) => { eprintln!("{e}"); 1 }
            }
        }
        // Developer mode: as a normal user, loopback only, input printed, never injected.
        Some("dev") => dev_mode::run(&args[2..]),
        Some("off") => match pipes::send_off(CONTROL_PIPE) {
            Ok(()) => {
                println!("off sent");
                0
            }
            Err(e) => {
                eprintln!("could not reach the service (not running?): {e}");
                1
            }
        },
        // What PPM sees: both answers, one JSON line each. Exit 1 when the service does not answer.
        Some("status") => {
            let mut code = 0;
            for req in [r#"{"cmd":"hello"}"#, r#"{"cmd":"status"}"#] {
                match pipes::control_request(CONTROL_PIPE, req) {
                    Ok(reply) => println!("{reply}"),
                    Err(e) => {
                        eprintln!("the service did not answer (not running?): {e}");
                        code = 1;
                        break;
                    }
                }
            }
            code
        }
        Some("check") => {
            match tailscale_pipe::status() {
                Ok(me) => {
                    println!("tailscale running: {}", me.running);
                    println!("magicdns name: {}", me.dns_name);
                    println!("ipv4: {:?}", me.ipv4());
                    println!("https certificate allowed for this name: {}", me.cert_domains.iter().any(|d| d == &me.dns_name));
                }
                Err(e) => println!("tailscale LocalAPI: {e} (run from an administrator shell)"),
            }
            match SpikeConfig::load(&InstallPaths::installed().config()) {
                Ok(cfg) => match run_deadline(unix_now(), &cfg) {
                    Ok(Some(d)) => println!("config ok (test install); a run started now would end in {} s", d - unix_now()),
                    Ok(None) => println!("config ok (real install): no expiry, no run limit"),
                    Err(r) => println!("config present but the service would refuse to start: {r}"),
                },
                Err(e) => println!("no usable config next to this exe: {e}"),
            }
            0
        }
        _ => {
            eprintln!("usage: ppm-console-host <service|off|status|check|dev|enroll-code|reopen|passkeys|remove-passkey>");
            2
        }
    };
    std::process::exit(code);
}

#[cfg(not(windows))]
fn main() {
    eprintln!("the console host is Windows-only");
    std::process::exit(2);
}
