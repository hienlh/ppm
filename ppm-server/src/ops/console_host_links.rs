//! The two ways into Remote Desktop, as the PPM Assistant reports them (`ppm_status` → `remoteDesktop`), so "what is
//! the remote desktop link?" has an answer on Telegram as well as in PPM. TS `console-host-links.ts` (f04c72f11).
//!
//! - **Tailscale**: the service's own page, `https://<name>.<tailnet>.ts.net:8444/`. It enrols passkeys and reaches
//!   every screen, and only opens on another device of the owner's tailnet.
//! - **Through PPM** (the relay): PPM's public address, then Remote Desktop. A new device gets in with a one-time code
//!   from "Add a device" on a device already enrolled.
//!
//! Both are read live: the address from the service's own status, PPM's from its tunnel. Nothing is stored, and
//! nothing here is a code, a token or a password.
use serde_json::{json, Map, Value};

const TAILSCALE_NEEDS: &str = "the Tailscale app on the device, signed in to the owner's Tailscale account; \
this page also enrols a new device's fingerprint";
const PPM_NEEDS: &str = "open the address, sign in to PPM, then Remote Desktop; a new device enrols with a \
one-time code from Add a device on a device already enrolled (QR code, fingerprint scan first)";
const ADD_DEVICE: &str = "In Remote Desktop on a device already enrolled: the Add a device button above the picture.";

/// TS `isStablePasskeyHost` (`src/shared/console-host.ts`): whether a passkey can stay bound to this hostname. A quick
/// tunnel's name changes every start, so a passkey made on it is lost the next time; an IP address cannot be a
/// WebAuthn RP ID.
pub(crate) fn is_stable_passkey_host(hostname: &str) -> bool {
    let h = hostname.to_lowercase();
    if h.is_empty() || h == "localhost" || h.ends_with(".trycloudflare.com") || h.contains(':') {
        return false;
    }
    let parts: Vec<&str> = h.split('.').collect();
    let dotted_quad = parts.len() == 4 && parts.iter().all(|p| (1..=3).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()));
    !dotted_quad && h.contains('.')
}

/// PPM's public address with a trailing slash, when it is a web origin (TS `originUrl`).
fn origin_url(url: Option<&str>) -> Option<(String, url::Url)> {
    let u = url::Url::parse(url?).ok()?;
    matches!(u.scheme(), "https" | "http").then(|| (format!("{}/", u.origin().ascii_serialization()), u))
}

/// Whether the relay can be used at `url`, and why not (TS `relayUsable`).
fn relay_usable(status: &Value, url: &url::Url) -> (bool, Option<&'static str>) {
    if status.get("relayEnabled") == Some(&Value::Bool(false)) {
        return (false, Some("the service was installed to accept Tailscale only"));
    }
    if url.scheme() != "https" {
        return (false, Some("PPM is not on HTTPS there, so the browser offers no passkeys"));
    }
    if !is_stable_passkey_host(url.host_str().unwrap_or("")) {
        return (false, Some("a temporary address: a passkey cannot be kept on it"));
    }
    (true, None)
}

/// TS `remoteDesktopLinks`: `status` is what `console_host_service::status_at` answers, `ppm_public_url` PPM's tunnel.
pub(crate) fn remote_desktop_links(status: &Value, ppm_public_url: Option<&str>) -> Value {
    let none = |host: &str| json!({ "consoleHost": host, "tailscale": null, "throughPpm": null, "addDevice": null });
    if status.get("supported") != Some(&Value::Bool(true)) {
        return none("unsupported");
    }
    // `absent` covers "not installed" and "switched off": the service stops when switched off.
    let console_host = match status.get("service").and_then(Value::as_str) {
        Some("on") => "on",
        Some("error") => "error",
        _ => "absent",
    };
    if console_host != "on" {
        return none(console_host);
    }
    let tailscale = match status.get("directOrigin").and_then(Value::as_str).filter(|o| !o.is_empty()) {
        Some(origin) => json!({
            "url": format!("{origin}/"),
            "listening": status.get("directListening").and_then(Value::as_bool),
            "needs": TAILSCALE_NEEDS,
        }),
        None => Value::Null,
    };
    let through_ppm = match origin_url(ppm_public_url) {
        Some((origin, parsed)) => {
            let (usable, why) = relay_usable(status, &parsed);
            let mut o = Map::new();
            o.insert("url".into(), json!(origin));
            o.insert("usable".into(), json!(usable));
            if let Some(why) = why {
                o.insert("why".into(), json!(why));
            }
            o.insert("needs".into(), json!(PPM_NEEDS));
            Value::Object(o)
        }
        None => Value::Null,
    };
    json!({ "consoleHost": console_host, "tailscale": tailscale, "throughPpm": through_ppm, "addDevice": ADD_DEVICE })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on() -> Value {
        json!({ "supported": true, "service": "on", "relayEnabled": true,
                "directOrigin": "https://hien-pc.tail1234.ts.net:8444", "directListening": true })
    }

    #[test]
    fn names_both_ways_in_while_the_service_is_on() {
        let r = remote_desktop_links(&on(), Some("https://pc.example.com"));
        assert_eq!(r["consoleHost"], "on");
        assert_eq!(r["tailscale"]["url"], "https://hien-pc.tail1234.ts.net:8444/");
        assert_eq!(r["tailscale"]["listening"], true);
        assert!(r["tailscale"]["needs"].as_str().unwrap().contains("Tailscale app"));
        assert_eq!(r["throughPpm"]["url"], "https://pc.example.com/");
        assert_eq!(r["throughPpm"]["usable"], true);
        assert!(r["throughPpm"].get("why").is_none());
        assert!(r["addDevice"].as_str().unwrap().contains("Add a device"));
        // TS's key order, as `JSON.stringify` writes it.
        let keys: Vec<&String> = r.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["consoleHost", "tailscale", "throughPpm", "addDevice"]);
        let keys: Vec<&String> = r["throughPpm"].as_object().unwrap().keys().collect();
        assert_eq!(keys, ["url", "usable", "needs"]);
    }

    #[test]
    fn says_why_the_relay_cannot_be_used_at_ppms_address() {
        let why = |status: &Value, url: &str| {
            let r = remote_desktop_links(status, Some(url));
            assert_eq!(r["throughPpm"]["usable"], false, "{url}");
            r["throughPpm"]["why"].as_str().unwrap().to_owned()
        };
        assert!(why(&on(), "https://abc.trycloudflare.com").contains("temporary"));
        assert!(why(&on(), "http://pc.example.com").contains("HTTPS"));
        let mut tailscale_only = on();
        tailscale_only["relayEnabled"] = json!(false);
        assert!(why(&tailscale_only, "https://pc.example.com").contains("Tailscale only"));
        let keys: Vec<String> =
            remote_desktop_links(&on(), Some("http://pc.example.com"))["throughPpm"].as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["url", "usable", "why", "needs"]);
    }

    #[test]
    fn leaves_out_what_it_does_not_know() {
        let mut status = on();
        status.as_object_mut().unwrap().remove("directOrigin");
        status.as_object_mut().unwrap().remove("directListening");
        let r = remote_desktop_links(&status, None);
        assert_eq!(r["tailscale"], Value::Null);
        assert_eq!(r["throughPpm"], Value::Null);
        // An origin with no listening flag reports `null`, as TS's `?? null`.
        let mut unknown = on();
        unknown.as_object_mut().unwrap().remove("directListening");
        assert_eq!(remote_desktop_links(&unknown, None)["tailscale"]["listening"], Value::Null);
        // Not a web origin: no PPM address.
        assert_eq!(remote_desktop_links(&on(), Some("ftp://pc.example.com"))["throughPpm"], Value::Null);
        assert_eq!(remote_desktop_links(&on(), Some("not a url"))["throughPpm"], Value::Null);
    }

    #[test]
    fn gives_no_links_when_the_service_is_not_running_or_not_offered_here() {
        assert_eq!(
            remote_desktop_links(&json!({ "supported": true, "service": "absent" }), Some("https://pc.example.com")),
            json!({ "consoleHost": "absent", "tailscale": null, "throughPpm": null, "addDevice": null })
        );
        assert_eq!(remote_desktop_links(&json!({ "supported": true, "service": "error" }), None)["consoleHost"], "error");
        assert_eq!(remote_desktop_links(&json!({ "supported": false, "service": "absent" }), None)["consoleHost"], "unsupported");
    }

    #[test]
    fn never_carries_a_code_token_or_password() {
        let text = remote_desktop_links(&on(), Some("https://pc.example.com/?token=secret#code=7K3M9QXR2ABP")).to_string();
        assert!(!text.contains("secret"));
        assert!(!text.contains("7K3M9QXR2ABP"));
    }

    #[test]
    fn stable_passkey_hosts_are_named_dns_hosts() {
        for host in ["pc.example.com", "PPM.Example.COM", "hien-pc.tail1.ts.net"] {
            assert!(is_stable_passkey_host(host), "{host}");
        }
        for host in ["", "localhost", "abc.trycloudflare.com", "192.168.1.10", "[::1]", "::1", "intranet"] {
            assert!(!is_stable_passkey_host(host), "{host}");
        }
        // TS's pattern is anchored to four groups of 1-3 digits; anything else with a dot is a name.
        assert!(is_stable_passkey_host("1.2.3.4.5"));
        assert!(is_stable_passkey_host("1234.1.1.1"));
    }
}
