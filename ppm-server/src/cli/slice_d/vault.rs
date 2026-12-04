//! Slice (d) Family 4 — `ppm vault` (`vault-cmd.ts`, `b22b8718`): whether each tier of the secret
//! vault is on and open, and a way to lock it. There is deliberately no command that reads, adds
//! or changes an item.

use super::{
    cmdr::{Cmd, Matches},
    ext::{js_stringify, request},
    js_field, js_number_string, js_to_number, js_truthy, js_value_string, ReqOpts, C_GREEN, C_RESET,
    C_YELLOW,
};
use crate::cli::client::CliClient;
use serde_json::{json, Value};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(30);

pub(super) fn family() -> Cmd {
    Cmd::new("vault", "The secret vault: status and lock (values are read only in PPM)")
        .sub(
            Cmd::new(
                "status",
                "Show which vault tiers are on, how many items each holds, and what is unlocked",
            )
            .opt("--json", "Print JSON"),
        )
        .sub(Cmd::new(
            "lock",
            "Lock every vault tier now: ends Settings' unlock and every chat's open window",
        ))
}

/// `left`: the seconds until `until`, rounded and floored at 0, then `s`. `until` is the field as
/// JS arithmetic reads it: a missing one is `undefined` (NaN), text that reads as a number is one.
fn left(until: Option<&Value>, now_ms: f64) -> String {
    let seconds = (js_to_number(until) - now_ms) / 1000.0;
    // `Math.round` rounds a half up (toward +Infinity); `Math.max(0, …)` keeps NaN.
    let rounded = (seconds + 0.5).floor();
    let clamped = if rounded.is_nan() { rounded } else { rounded.max(0.0) };
    format!("{}s", js_number_string(clamped))
}

/// The lines `ppm vault status` prints, for the wall clock `now_ms` (`Date.now()`).
fn status_lines(s: &Value, now_ms: f64) -> Vec<String> {
    let mut lines = vec![format!("Public:  {} item(s)", js_field(s, "publicCount"))];
    let grants: &[Value] = s["grants"].as_array().map(Vec::as_slice).unwrap_or_default();
    for (tier, label) in [("secure", "Secure: "), ("sealed", "Sealed: ")] {
        let t = &s["tiers"][tier];
        if !js_truthy(&t["enabled"]) {
            lines.push(format!("{label} off"));
            continue;
        }
        let open: Vec<&Value> = grants.iter().filter(|g| g["tier"].as_str() == Some(tier)).collect();
        let lock = if js_to_number(t.get("lockedUntil")) > now_ms {
            format!(" {C_YELLOW}locked out for {}{C_RESET}", left(t.get("lockedUntil"), now_ms))
        } else {
            String::new()
        };
        let state = if open.is_empty() {
            "locked".to_owned()
        } else {
            let each: Vec<String> = open
                .iter()
                .map(|g| {
                    let who = if js_truthy(&g["settings"]) { "Settings" } else { "a chat" };
                    format!("{who}, {}", left(g.get("expiresAt"), now_ms))
                })
                .collect();
            format!("{} unlock(s) open ({})", open.len(), each.join("; "))
        };
        lines.push(format!("{label} {} item(s), {state}{lock}", js_field(t, "itemCount")));
    }
    lines
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_millis() as f64)
}

pub(super) async fn run(client: &mut CliClient, m: Matches) {
    match m.path.get(1).map(String::as_str) {
        Some("status") => {
            let s = request(client, "GET", "/vault/status", None, TIMEOUT, ReqOpts::default()).await;
            if m.flag("--json") {
                println!("{}", js_stringify(&s, Some(2)));
            } else {
                for line in status_lines(&s, now_ms()) {
                    println!("{line}");
                }
            }
        }
        Some("lock") => {
            let r = request(client, "POST", "/vault/lock", Some(json!({})), TIMEOUT, ReqOpts::default()).await;
            let closed = &r["closed"];
            let ended = if js_truthy(closed) {
                format!(" ({} open unlock(s) ended)", js_value_string(closed))
            } else {
                String::new()
            };
            println!("{C_GREEN}✓{C_RESET} Vault locked{ended}.");
        }
        other => unreachable!("not a vault command: {other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: f64 = 1_000_000.0;

    #[test]
    fn a_tier_is_off_locked_or_open_with_who_holds_each_unlock() {
        let s = json!({
            "publicCount": 3,
            "tiers": {
                "secure": {"enabled": false},
                "sealed": {"enabled": true, "itemCount": 2, "lockedUntil": 0},
            },
            "grants": [],
        });
        assert_eq!(
            status_lines(&s, NOW),
            ["Public:  3 item(s)", "Secure:  off", "Sealed:  2 item(s), locked"]
        );
        let open = json!({
            "publicCount": 0,
            "tiers": {
                "secure": {"enabled": true, "itemCount": 1, "lockedUntil": NOW + 30_000.0},
                "sealed": {"enabled": true, "itemCount": 0, "lockedUntil": NOW - 1.0},
            },
            "grants": [
                {"tier": "secure", "expiresAt": NOW + 90_400.0, "settings": true},
                {"tier": "secure", "expiresAt": NOW + 500.0, "settings": false},
                {"tier": "sealed", "expiresAt": NOW + 1.0},
            ],
        });
        assert_eq!(
            status_lines(&open, NOW),
            [
                "Public:  0 item(s)",
                "Secure:  1 item(s), 2 unlock(s) open (Settings, 90s; a chat, 1s) \x1b[33mlocked out for 30s\x1b[0m",
                "Sealed:  0 item(s), 1 unlock(s) open (a chat, 0s)",
            ]
        );
    }

    #[test]
    fn seconds_left_round_a_half_up_never_go_below_zero_and_keep_nan() {
        let at = |v: Value| left(Some(&v), NOW);
        assert_eq!(at(json!(NOW + 1_500.0)), "2s");
        assert_eq!(at(json!(NOW + 1_499.0)), "1s");
        assert_eq!(at(json!(NOW - 5_000.0)), "0s");
        assert_eq!(at(json!(NOW - 500.0)), "0s");
        assert_eq!(at(Value::Null), "0s");
        assert_eq!(at(json!("soon")), "NaNs");
        assert_eq!(left(Some(&json!(null)), 0.0), "0s");
        // A missing field is `undefined`, which makes NaN; text that reads as a number is a number.
        assert_eq!(left(None, NOW), "NaNs");
        assert_eq!(at(json!("1001500")), "2s");
        assert_eq!(at(json!([1_001_500])), "2s");
        assert_eq!(at(json!(true)), "0s");
    }

    #[test]
    fn missing_fields_print_as_javascript_prints_them() {
        let lines = status_lines(&json!({"tiers": {"secure": {"enabled": true}}}), NOW);
        assert_eq!(lines[0], "Public:  undefined item(s)");
        assert_eq!(lines[1], "Secure:  undefined item(s), locked");
        assert_eq!(lines[2], "Sealed:  off");
    }

    #[test]
    fn a_grant_with_no_expiry_shows_nan_and_a_missing_lock_time_is_not_a_lock() {
        let s = json!({
            "publicCount": 0,
            "tiers": {"secure": {"enabled": true, "itemCount": 1}, "sealed": {"enabled": false}},
            "grants": [{"tier": "secure", "settings": true}],
        });
        assert_eq!(status_lines(&s, NOW)[1], "Secure:  1 item(s), 1 unlock(s) open (Settings, NaNs)");
        // `lockedUntil` and `expiresAt` given as text count as numbers.
        let text = json!({
            "publicCount": 0,
            "tiers": {"secure": {"enabled": true, "itemCount": 0, "lockedUntil": "1030000"}, "sealed": {"enabled": false}},
            "grants": [{"tier": "secure", "expiresAt": "1090400"}],
        });
        assert_eq!(
            status_lines(&text, NOW)[1],
            "Secure:  0 item(s), 1 unlock(s) open (a chat, 90s) \x1b[33mlocked out for 30s\x1b[0m"
        );
    }
}
