//! `ppm console-host status | off` (`76b70b9d1:src/cli/commands/console-host-cmd.ts`): the Remote
//! Desktop service that also reaches the sign-in, lock and UAC screens. Like every command these go
//! through the running PPM (`/api/console-host`), so what they show and do is what Settings shows and
//! does. With no PPM running they ask the service's control pipe themselves, after saying so: neither
//! touches PPM's database. They can only read its state or switch it off.
//!
//! Where no service exists (everything but Windows) the answer is the same on both paths: the status
//! is `supported: false`, and `off` says the service is not running.

use super::project_ctx::fail;
use crate::cli::{
    client::{CliClient, CliContext, ClientError},
    slice_d::{cmdr::{Cmd, Matches}, js_number_string, js_truthy, pretty_json},
};
use serde_json::{json, Value};
use std::time::Duration;

/// `serverRequest`'s default timeout.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) fn family() -> Cmd {
    Cmd::new("console-host", "Remote Desktop service (sign-in, lock and UAC screens): status and emergency off")
        .sub(
            Cmd::new(
                "status",
                "Show whether the service is installed and running, and which path Remote Desktop has been using",
            )
            .opt("--json", "print the status as JSON"),
        )
        .sub(Cmd::new("off", "Switch the service off now. Switching it back on needs an administrator"))
}

pub(super) async fn run(ctx: CliContext, m: &Matches) {
    let mut client = CliClient::new(ctx);
    match m.path.get(1).map(String::as_str) {
        Some("status") => status(&mut client, m.flag("--json")).await,
        Some("off") => off(&mut client).await,
        other => unreachable!("cmdr matched a console-host path no handler owns: {other:?}"),
    }
}

async fn status(client: &mut CliClient, json_out: bool) {
    let overview = match client.request_raw("GET", "/console-host/status", None, None, REQUEST_TIMEOUT).await {
        Ok(v) => v,
        Err(ClientError::ServerDown(_)) => {
            eprintln!("→ No PPM is running; asked the service directly");
            let mut s = service::status();
            s["paths"] = crate::ops::console_host::read_path_stats(&client.context().home);
            s
        }
        // The reference lets this one escape its action, and the runtime reports it as an uncaught error.
        Err(other) => fail(&other.to_string()),
    };
    println!("{}", if json_out { pretty_json(&overview) } else { format_status(&overview) });
}

async fn off(client: &mut CliClient) {
    let body = serde_json::to_vec(&json!({})).unwrap_or_else(|_| b"{}".to_vec());
    match client.request_raw("POST", "/console-host/off", Some("application/json"), Some(&body), REQUEST_TIMEOUT).await {
        Ok(_) => {}
        Err(ClientError::ServerDown(_)) => {
            eprintln!("→ No PPM is running; asked the service directly");
            if let Err(why) = service::off() {
                eprintln!("Could not switch the service off: {why}");
                std::process::exit(1);
            }
        }
        Err(other) => {
            eprintln!("Could not switch the service off: {other}");
            std::process::exit(1);
        }
    }
    println!("The service is off. Remote Desktop uses the old path until an administrator switches it back on.");
}

/// The service's control pipe, which the CLI asks itself when no PPM answers.
mod service {
    use serde_json::{json, Value};

    /// `getConsoleHostStatus()` where no service exists: the old Remote Desktop is the only path.
    #[cfg(not(windows))]
    pub(super) fn status() -> Value {
        json!({ "supported": false, "service": "absent" })
    }

    /// `turnConsoleHostOff()` where no service exists: the control pipe's name is not there to connect to.
    #[cfg(not(windows))]
    pub(super) fn off() -> Result<(), String> {
        Err("the service is not running".to_owned())
    }

    // STUB(ppm/10): the Windows service's control pipe (`\\.\pipe\ProtectedPrefix\Administrators\ppm-console-host-control`,
    // `hello` + `status` / `off`, reduced as `console-host-status.ts` does) is not part of this build yet, so the
    // answer says so instead of guessing at "installed" or "not installed".
    #[cfg(windows)]
    pub(super) fn status() -> Value {
        json!({ "supported": true, "service": "error", "error": "the service did not answer (this build cannot reach the service's control pipe yet)" })
    }

    #[cfg(windows)]
    pub(super) fn off() -> Result<(), String> {
        Err("the service did not answer (this build cannot reach the service's control pipe yet)".to_owned())
    }
}

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn truthy(v: &Value, key: &str) -> bool {
    v.get(key).is_some_and(js_truthy)
}

/// `new Date(ms).toISOString()`.
fn iso(ms: &Value) -> String {
    ms.as_i64()
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_else(|| "Invalid Date".to_owned())
}

fn number(v: &Value) -> f64 {
    v.as_f64().unwrap_or(f64::NAN)
}

/// `serviceLine`.
fn service_line(s: &Value) -> String {
    if !truthy(s, "supported") {
        return "not available on this platform (the old Remote Desktop is used)".to_owned();
    }
    match text(s, "service") {
        Some("absent") => "not installed or switched off (the old Remote Desktop is used)".to_owned(),
        Some("off") => "installed, switched off".to_owned(),
        Some("on") => "running".to_owned(),
        _ => match text(s, "error").filter(|e| !e.is_empty()) {
            Some(error) => format!("not answering ({error})"),
            None => "not answering".to_owned(),
        },
    }
}

/// `formatConsoleHostStatus`.
pub(super) fn format_status(s: &Value) -> String {
    let mut lines = vec![format!("Service:        {}", service_line(s))];
    if truthy(s, "coreVersion") || truthy(s, "uiVersion") {
        let shown = |key: &str| text(s, key).map_or_else(|| "?".to_owned(), str::to_owned);
        lines.push(format!("Versions:       core {}, viewer {}", shown("coreVersion"), shown("uiVersion")));
    }
    if let Some(relay) = s.get("relayEnabled") {
        lines.push(format!("Through PPM:    {}", if js_truthy(relay) { "allowed" } else { "switched off at install" }));
    }
    if let Some(mode) = text(s, "mode").filter(|m| !m.is_empty()) {
        let shown = if mode == "test" {
            match s.get("expiresAt").filter(|e| js_truthy(e)) {
                Some(at) => format!("test, stops working {}", iso(at)),
                None => "test".to_owned(),
            }
        } else {
            "permanent".to_owned()
        };
        lines.push(format!("Mode:           {shown}"));
    }
    if let Some(origin) = text(s, "directOrigin").filter(|o| !o.is_empty()) {
        let note = if s.get("directListening") == Some(&Value::Bool(false)) { " (not listening)" } else { "" };
        lines.push(format!("Tailscale page: {origin}{note}"));
    }
    if let Some(session) = s.get("session").filter(|v| js_truthy(v)) {
        let path = if text(session, "path") == Some("direct") { "Tailscale" } else { "through PPM" };
        lines.push(format!("Session now:    {path}, since {}", iso(&session["since"])));
    }
    if let Some(tunnel) = s.get("tunnel").filter(|v| js_truthy(v)) {
        let rights = if text(tunnel, "rights") == Some("full") { "full rights" } else { "your account's rights" };
        lines.push(format!("Own address:    https://{} ({rights})", text(tunnel, "hostname").unwrap_or("undefined")));
    }
    if let Some(lockout) = s.get("lockout").filter(|v| js_truthy(v)) {
        let doors: Vec<&str> = [("direct", "Tailscale"), ("relay", "through PPM"), ("tunnel", "own address")]
            .iter()
            .filter(|(key, _)| truthy(lockout, key))
            .map(|(_, name)| *name)
            .collect();
        if !doors.is_empty() {
            lines.push(format!("Locked out:     {} (too many failed attempts)", doors.join(" and ")));
        }
    }
    let counts = &s["paths"]["counts"];
    let count = |key: &str| number(&counts[key]);
    lines.push(format!(
        "Openings:       Tailscale {}, through PPM {}, old path {}, blocked {}",
        js_number_string(count("direct") + count("direct-window")),
        js_number_string(count("relay")),
        js_number_string(count("legacy")),
        js_number_string(count("blocked")),
    ));
    lines.push(format!("Old path used:  {} time(s) on this machine", js_number_string(number(&s["paths"]["fallbacks"]))));
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths() -> Value {
        json!({ "counts": { "direct": 3, "direct-window": 1, "relay": 2, "legacy": 1, "blocked": 0 }, "fallbacks": 1 })
    }

    #[test]
    fn a_running_service_shows_versions_its_address_and_the_counts() {
        let out = format_status(&json!({
            "supported": true, "service": "on", "coreVersion": "1.0.0", "uiVersion": "1.0.3", "relayEnabled": true,
            "directOrigin": "https://hien-pc.tail1.ts.net:8444", "directListening": true, "mode": "test",
            "expiresAt": 1_796_169_600_000_i64,
            "session": { "path": "relay", "since": 1_796_108_400_000_i64 },
            "lockout": { "direct": false, "relay": true, "tunnel": true },
            "tunnel": { "hostname": "pc.example.com", "rights": "user" },
            "paths": paths(),
        }));
        for line in [
            "Service:        running",
            "Versions:       core 1.0.0, viewer 1.0.3",
            "Through PPM:    allowed",
            "Tailscale page: https://hien-pc.tail1.ts.net:8444",
            "Session now:    through PPM, since 2026-12-01T07:00:00.000Z",
            "Mode:           test, stops working 2026-12-02T00:00:00.000Z",
            "Locked out:     through PPM and own address (too many failed attempts)",
            "Own address:    https://pc.example.com (your account's rights)",
            "Openings:       Tailscale 4, through PPM 2, old path 1, blocked 0",
            "Old path used:  1 time(s) on this machine",
        ] {
            assert!(out.lines().any(|l| l == line), "missing {line:?} in\n{out}");
        }
    }

    #[test]
    fn no_service_says_the_old_path_is_in_use() {
        let absent = format_status(&json!({ "supported": true, "service": "absent", "paths": paths() }));
        assert!(absent.contains("not installed or switched off (the old Remote Desktop is used)"));
        let unsupported = format_status(&json!({ "supported": false, "service": "absent", "paths": paths() }));
        assert!(unsupported.contains("not available on this platform"));
    }

    #[test]
    fn the_other_service_states_and_optional_lines() {
        let line = |s: Value| format_status(&s).lines().next().unwrap().to_owned();
        assert_eq!(line(json!({ "supported": true, "service": "off", "paths": paths() })), "Service:        installed, switched off");
        assert_eq!(
            line(json!({ "supported": true, "service": "error", "error": "the service refused hello", "paths": paths() })),
            "Service:        not answering (the service refused hello)"
        );
        assert_eq!(line(json!({ "supported": true, "service": "error", "paths": paths() })), "Service:        not answering");
        let out = format_status(&json!({
            "supported": true, "service": "on", "uiVersion": "2", "relayEnabled": false, "mode": "real",
            "directOrigin": "https://a.ts.net:8444", "directListening": false,
            "session": { "path": "direct", "since": 0 }, "tunnel": { "hostname": "x.example.com", "rights": "full" },
            "lockout": { "direct": true, "relay": true, "tunnel": false }, "paths": paths(),
        }));
        for line in [
            "Versions:       core ?, viewer 2",
            "Through PPM:    switched off at install",
            "Mode:           permanent",
            "Tailscale page: https://a.ts.net:8444 (not listening)",
            "Session now:    Tailscale, since 1970-01-01T00:00:00.000Z",
            "Own address:    https://x.example.com (full rights)",
            "Locked out:     Tailscale and through PPM (too many failed attempts)",
        ] {
            assert!(out.lines().any(|l| l == line), "missing {line:?} in\n{out}");
        }
        assert!(!format_status(&json!({ "supported": true, "service": "on", "lockout": { "direct": false, "relay": false }, "paths": paths() })).contains("Locked out"));
    }
}
