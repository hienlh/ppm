//! Slice (d) — `ppm forward` (`forward-cmd.ts`, `76b70b9d1`): the Port Forwarding panel's forwards,
//! through `/api/tunnels` on the running PPM. A forward is a child of the server that started it,
//! so there is no fallback in this process: one started here would end with the command.
//!
//! `stop` keeps the Assistant's own-forward rule (`pickOwnForward`): it reads the server's list and
//! stops only a forward that server started, never PPM's public link or another program's (or
//! another PPM's) cloudflared — the route itself would kill any unprotected one. `start` is refused
//! from an AI chat (advisory): a forward puts a port on an address until someone stops it, and the
//! Assistant's `port_forward_start` shows the user a card for that.

use super::{
    cmdr::{Cmd, Matches},
    ext::{js_stringify, request},
    fail, js_number_string, js_str_to_number, js_value_string,
    table::print_table,
    ReqOpts, C_DIM, C_GREEN, C_RESET, C_YELLOW,
};
use crate::{
    assistant::tunnel_tools::{not_own_pid, own_forwards_in_list, pick_own_forward},
    cli::client::{in_ai_chat, CliClient},
};
use serde_json::{json, Value};
use std::time::Duration;

const FORWARDS_SERVER_ONLY: &str =
    "Port forwards live in the running PPM: a forward started from here would end with this command.";
const LIST_TIMEOUT: Duration = Duration::from_secs(30);
const START_TIMEOUT: Duration = Duration::from_secs(120);
/// The largest pid `pickOwnForward`'s port here reads; past it no forward can carry the pid.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

pub(super) fn family() -> Cmd {
    Cmd::new("forward", "Forward a localhost port, as the Port Forwarding panel does")
        .sub(
            Cmd::new("list", "List the forwards and the other cloudflared on this machine; `stop` takes only this PPM's")
                .opt("--json", "Print JSON"),
        )
        .sub(
            Cmd::new(
                "start <port>",
                "Forward a localhost port: a public quick tunnel, or --via tailscale for your tailnet only. Refused from an AI chat (use port_forward_start)",
            )
            .opt_default("--via <transport>", "cloudflare or tailscale", "\"cloudflare\""),
        )
        .sub(Cmd::new("stop <pid>", "Stop a forward this PPM started (never PPM's public link or another program's tunnel)"))
}

/// `tunnelsRequest`: the running PPM's `/api/tunnels<sub>`, never this process.
async fn tunnels_request(client: &mut CliClient, method: &str, sub: &str, body: Option<Value>, timeout: Duration) -> Value {
    let opts = ReqOpts { server_only: Some(FORWARDS_SERVER_ONLY), progress: timeout > LIST_TIMEOUT, timeout_hint: None };
    request(client, method, &format!("/tunnels{sub}"), body, timeout, opts).await
}

/// `readForwards`: the server's fresh list (not its few-seconds cache), which rows it started, and
/// whether its machine-wide scan finished.
async fn read_forwards(client: &mut CliClient) -> (Vec<Value>, bool) {
    let list = tunnels_request(client, "GET", "?detail=1&force=1", None, LIST_TIMEOUT).await;
    let tunnels = list.get("tunnels").and_then(Value::as_array).cloned().unwrap_or_default();
    (tunnels, list.get("scanFailed") == Some(&Value::Bool(true)))
}

/// `typeof t.pid === "number" && ownPids.has(t.pid)`.
fn is_own(row: &Value, own_pids: &[i64]) -> bool {
    row.get("pid").and_then(Value::as_f64).is_some_and(|pid| own_pids.iter().any(|p| *p as f64 == pid))
}

fn started_by(row: &Value, own: bool) -> &'static str {
    if own {
        "this PPM"
    } else if row.get("source").and_then(Value::as_str) == Some("app") {
        "PPM's public link"
    } else {
        "another program"
    }
}

/// `String(value ?? "")`.
fn text_or_empty(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(v) => js_value_string(v),
    }
}

fn table_rows(tunnels: &[Value], own_pids: &[i64]) -> Vec<Vec<String>> {
    tunnels
        .iter()
        .map(|t| {
            let own = is_own(t, own_pids);
            vec![
                text_or_empty(t.get("pid")),
                text_or_empty(t.get("port")),
                if t.get("via").and_then(Value::as_str) == Some("tailscale") { "tailscale" } else { "cloudflare" }.to_owned(),
                started_by(t, own).to_owned(),
                t.get("url").and_then(Value::as_str).unwrap_or("").to_owned(),
            ]
        })
        .collect()
}

/// `{ ...t, stoppable }` for each row.
fn json_rows(tunnels: &[Value], own_pids: &[i64]) -> Vec<Value> {
    tunnels
        .iter()
        .map(|t| {
            let mut row = t.as_object().cloned().unwrap_or_default();
            row.insert("stoppable".into(), Value::Bool(is_own(t, own_pids)));
            Value::Object(row)
        })
        .collect()
}

/// `parsePositive`: `Number(value)`, a whole number of at least 1.
fn parse_positive(value: &str, what: &str) -> f64 {
    let n = js_str_to_number(value);
    if !(n.is_finite() && n.fract() == 0.0 && n >= 1.0) {
        fail(&format!("{what} must be a positive whole number"));
    }
    n
}

pub(super) async fn run(client: &mut CliClient, m: Matches) {
    match m.path.get(1).map(String::as_str) {
        Some("list") => list(client, m.flag("--json")).await,
        Some("start") => start(client, m.arg(0).unwrap_or_default(), m.value("--via").unwrap_or("cloudflare")).await,
        Some("stop") => stop(client, m.arg(0).unwrap_or_default()).await,
        other => unreachable!("not a forward command: {other:?}"),
    }
}

async fn list(client: &mut CliClient, json_out: bool) {
    let (tunnels, scan_failed) = read_forwards(client).await;
    let own_pids: Vec<i64> = own_forwards_in_list(&tunnels).iter().map(|f| f.pid).collect();
    if json_out {
        let out = json!({ "tunnels": json_rows(&tunnels, &own_pids), "scanFailed": scan_failed });
        return println!("{}", js_stringify(&out, Some(2)));
    }
    if tunnels.is_empty() {
        println!("{C_DIM}No forwards.{C_RESET}");
    } else {
        print_table(&["PID", "Port", "Via", "Started by", "Address"], &table_rows(&tunnels, &own_pids));
    }
    if scan_failed {
        println!("{C_YELLOW}!{C_RESET} The machine-wide scan did not finish: other programs' tunnels are as last seen.");
    }
}

async fn start(client: &mut CliClient, port_arg: &str, via: &str) {
    if in_ai_chat() {
        fail(
            "ppm forward start is refused here from an AI chat: a forward puts a port on an address until someone stops it. \
             Use the Assistant's port_forward_start tool (it shows the user a card), or give the user the command.",
        );
    }
    let port = parse_positive(port_arg, "The port");
    if port > 65535.0 {
        fail("The port must be from 1 to 65535");
    }
    if via != "cloudflare" && via != "tailscale" {
        fail("--via must be cloudflare or tailscale");
    }
    let made = tunnels_request(client, "POST", "", Some(json!({ "port": port as u16, "via": via })), START_TIMEOUT).await;
    let reach = if via == "tailscale" { "devices on your tailnet" } else { "anyone with the address (no PPM login)" };
    let address = match made.get("url") {
        None | Some(Value::Null) => "(no address yet)".to_owned(),
        Some(url) => js_value_string(url),
    };
    println!("{C_GREEN}✓{C_RESET} Port {} forwarded over {via}: {address}", port as u16);
    println!("{C_DIM}Reachable by {reach}. It runs until `ppm forward stop` or until PPM restarts.{C_RESET}");
}

async fn stop(client: &mut CliClient, pid_arg: &str) {
    let pid = parse_positive(pid_arg, "The pid");
    let (tunnels, _) = read_forwards(client).await;
    let own = own_forwards_in_list(&tunnels);
    let target = if pid > MAX_SAFE_INTEGER {
        Err(not_own_pid(&js_number_string(pid)))
    } else {
        pick_own_forward(&own, &json!({ "pid": pid as i64 }))
    };
    let target = target.unwrap_or_else(|e| fail(&e));
    tunnels_request(client, "DELETE", &format!("/{}", target.pid), None, LIST_TIMEOUT).await;
    println!("{C_GREEN}✓{C_RESET} Stopped forwarding port {} (pid {}, {})", target.port, target.pid, target.via);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows() -> Vec<Value> {
        vec![
            json!({"pid": 11, "port": 3000, "url": "https://a.trycloudflare.com", "source": "ppm", "via": "cloudflare"}),
            json!({"pid": 12, "port": 3001, "url": "https://b.ts.net", "source": "ppm", "via": "tailscale"}),
            json!({"pid": 13, "port": 8080, "url": "https://ppm.example", "source": "app", "protected": true}),
            json!({"pid": 14, "port": null, "source": "external"}),
            json!({"port": 9}),
        ]
    }

    #[test]
    fn the_table_names_who_started_each_forward() {
        let rows = rows();
        let own: Vec<i64> = own_forwards_in_list(&rows).iter().map(|f| f.pid).collect();
        assert_eq!(own, [11, 12]);
        assert_eq!(
            table_rows(&rows, &own),
            [
                ["11", "3000", "cloudflare", "this PPM", "https://a.trycloudflare.com"],
                ["12", "3001", "tailscale", "this PPM", "https://b.ts.net"],
                ["13", "8080", "cloudflare", "PPM's public link", "https://ppm.example"],
                ["14", "", "cloudflare", "another program", ""],
                ["", "9", "cloudflare", "another program", ""],
            ]
        );
    }

    #[test]
    fn json_rows_add_stoppable_after_the_row_fields() {
        let rows = rows();
        let out = json_rows(&rows[..3], &[11, 12]);
        assert_eq!(out[0]["stoppable"], true);
        assert_eq!(out[2]["stoppable"], false);
        assert_eq!(out[0].as_object().unwrap().keys().last().map(String::as_str), Some("stoppable"));
        // A row that already says stoppable keeps its place, with this PPM's answer.
        let again = json_rows(&[json!({"stoppable": "x", "pid": 11})], &[11]);
        assert_eq!(js_stringify(&again[0], None), r#"{"stoppable":true,"pid":11}"#);
    }
}
