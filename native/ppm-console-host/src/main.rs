//! `ppm-console-host-spike.exe`
//!
//! - `service`: what the Service Control Manager runs (install.ps1 registers exactly this).
//! - `worker <up-pipe> <down-pipe>`: started by the service inside the console session.
//! - `off`: ask a running spike to stop (any signed-in user may).
//! - `check`: read-only report for an admin shell: Tailscale state, certificate, config, expiry.
//! - `dev --state <dir> ...`: the protocol on a developer PC for end-to-end tests (no service, no SYSTEM).
//! - `enroll-code <direct|relay>`: from an elevated shell, ask the running service for one code.
//! - `reopen <direct|relay>`: from an elevated shell, clear a path's lockout.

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
        // From an elevated shell: one enrollment code, printed once, never stored.
        // From an elevated shell: `enroll-code` prints one code (never stored); `reopen` clears a
        // path's lockout, a path turned off for the day included.
        Some(cmd @ ("enroll-code" | "reopen")) if matches!(args.get(2).map(String::as_str), Some("direct" | "relay")) => {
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
        // Developer mode: as a normal user, loopback only, input printed, never injected.
        Some("dev") => dev_mode::run(&args[2..]),
        Some("off") => match pipes::send_off(CONTROL_PIPE) {
            Ok(()) => {
                println!("off sent");
                0
            }
            Err(e) => {
                eprintln!("could not reach the spike (not running?): {e}");
                1
            }
        },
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
            let exe = std::env::current_exe().unwrap_or_default();
            match SpikeConfig::load(&InstallPaths::from_exe(&exe).config()) {
                Ok(cfg) => match run_deadline(unix_now(), &cfg) {
                    Ok(Some(d)) => println!("config ok (test install); a run started now would end in {} s", d - unix_now()),
                    Ok(None) => println!("config ok (real install): no expiry, no run limit"),
                    Err(r) => println!("config present but the spike would refuse to start: {r}"),
                },
                Err(e) => println!("no usable config next to this exe: {e}"),
            }
            0
        }
        _ => {
            eprintln!("usage: ppm-console-host-spike <service|off|check|dev|enroll-code|reopen>");
            2
        }
    };
    std::process::exit(code);
}

#[cfg(not(windows))]
fn main() {
    eprintln!("the console host spike is Windows-only");
    std::process::exit(2);
}
