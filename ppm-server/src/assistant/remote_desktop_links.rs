//! The two ways into Remote Desktop, as the PPM Assistant reports them (`ppm_status` → `remoteDesktop`,
//! `console-host-links.ts`), so "what is the remote desktop link?" has an answer on Telegram as well as in PPM:
//!
//! - **Tailscale**: the service's own page, `https://<name>.<tailnet>.ts.net:8444/`. It enrols passkeys and reaches
//!   every screen, and only opens on another device of the owner's tailnet.
//! - **Through PPM** (the relay): PPM's public address, then Remote Desktop. A new device gets in with a one-time code
//!   from "Add a device" on a device already enrolled.
//!
//! Both are read live: the address from the service's own status, PPM's from its tunnel. Nothing is stored, and
//! nothing here is a code, a token or a password.
use serde_json::{json, Value};

const TAILSCALE_NEEDS: &str =
    "the Tailscale app on the device, signed in to the owner's Tailscale account; this page also enrols a new device's fingerprint";
const PPM_NEEDS: &str = "open the address, sign in to PPM, then Remote Desktop, which opens at once with your own account's rights (the sign-in and lock screens and administrator prompts need Tailscale); a new device enrols with a one-time code from Add a device on a device already enrolled (QR code, fingerprint scan first)";

/// Whether a passkey can stay bound to this hostname (`isStablePasskeyHost`): a quick tunnel's name changes every
/// start, so a passkey made on it is lost the next time; an IP address cannot be a WebAuthn RP ID.
pub(crate) fn is_stable_passkey_host(hostname: &str) -> bool {
    let h = hostname.to_ascii_lowercase();
    if h.is_empty() || h == "localhost" || h.ends_with(".trycloudflare.com") || h.contains(':') {
        return false;
    }
    let ipv4 = h.split('.').count() == 4 && h.split('.').all(|p| !p.is_empty() && p.len() <= 3 && p.bytes().all(|b| b.is_ascii_digit()));
    !ipv4 && h.contains('.')
}

/// PPM's public address with a trailing slash, when it is a web origin: no path, query or fragment.
fn origin_url(url: Option<&str>) -> Option<url::Url> {
    let u = url::Url::parse(url?).ok()?;
    matches!(u.scheme(), "https" | "http").then_some(())?;
    url::Url::parse(&format!("{}/", u.origin().ascii_serialization())).ok()
}

/// `remoteDesktopLinks`: from the Console Host service's status and PPM's public address.
pub(crate) fn remote_desktop_links(status: &Value, ppm_public_url: Option<&str>) -> Value {
    let none = |state: &str| json!({"consoleHost": state, "tailscale": null, "throughPpm": null, "addDevice": null});
    if status["supported"] != true {
        return none("unsupported");
    }
    let state = match status["service"].as_str() {
        Some("on") => "on",
        Some("error") => "error",
        _ => "absent",
    };
    if state != "on" {
        return none(state);
    }
    let tailscale = status["directOrigin"].as_str().filter(|o| !o.is_empty()).map(|o| {
        json!({"url": format!("{o}/"), "listening": status["directListening"].as_bool(), "needs": TAILSCALE_NEEDS})
    });
    let through_ppm = origin_url(ppm_public_url).map(|u| {
        let mut v = json!({"url": u.as_str()});
        let why = if status["relayEnabled"] == false {
            Some("the service was installed to accept Tailscale only")
        } else if u.scheme() != "https" {
            Some("PPM is not on HTTPS there, so the browser offers no passkeys")
        } else if !is_stable_passkey_host(u.host_str().unwrap_or("")) {
            Some("a temporary address: a passkey cannot be kept on it")
        } else {
            None
        };
        v["usable"] = json!(why.is_none());
        if let Some(why) = why {
            v["why"] = json!(why);
        }
        v["needs"] = json!(PPM_NEEDS);
        v
    });
    // How admin screens open (a passkey, or the owner's own Tailscale devices): absent from a service older than the setting.
    let admin_unlock = crate::ops::console_host_admin_unlock::state_from(status.get("adminUnlock"));
    let admin_screens = admin_unlock.as_ref().map_or("Admin screens need a passkey.", crate::ops::console_host_admin_unlock::describe);
    json!({
        "consoleHost": "on",
        "tailscale": tailscale,
        "throughPpm": through_ppm,
        "addDevice": "In Remote Desktop on a device already enrolled: the Add a device button above the picture.",
        "adminUnlock": admin_unlock,
        "adminScreens": admin_screens,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on() -> Value {
        json!({"supported": true, "service": "on", "relayEnabled": true, "directOrigin": "https://hien-pc.tail1234.ts.net:8444", "directListening": true})
    }

    /// `console-host-links.test.ts`.
    #[test]
    fn names_both_ways_in_while_the_service_is_on() {
        let r = remote_desktop_links(&on(), Some("https://pc.example.com"));
        assert_eq!(r["consoleHost"], "on");
        assert_eq!(r["tailscale"]["url"], "https://hien-pc.tail1234.ts.net:8444/");
        assert_eq!(r["tailscale"]["listening"], true);
        assert!(r["tailscale"]["needs"].as_str().unwrap().contains("Tailscale app"));
        assert_eq!((r["throughPpm"]["url"].as_str(), r["throughPpm"]["usable"].as_bool()), (Some("https://pc.example.com/"), Some(true)));
        assert!(r["addDevice"].as_str().unwrap().contains("Add a device"));
    }

    #[test]
    fn says_why_the_relay_cannot_be_used_at_ppms_address() {
        let why = |status: &Value, url| remote_desktop_links(status, Some(url))["throughPpm"]["why"].as_str().unwrap_or("").to_owned();
        assert!(why(&on(), "https://abc.trycloudflare.com").contains("temporary"));
        assert!(why(&on(), "http://pc.example.com").contains("HTTPS"));
        let mut tailscale_only = on();
        tailscale_only["relayEnabled"] = json!(false);
        assert!(why(&tailscale_only, "https://pc.example.com").contains("Tailscale only"));
    }

    #[test]
    fn says_how_admin_screens_open_and_falls_back_to_passkey_for_an_older_service() {
        let mut status = on();
        status["adminUnlock"] = json!({"ceiling": "tailscale-device", "preference": "tailscale-device", "effective": "tailscale-device"});
        let r = remote_desktop_links(&status, None);
        assert_eq!(r["adminUnlock"]["effective"], "tailscale-device");
        assert!(r["adminScreens"].as_str().unwrap().contains("without a passkey"));
        let old = remote_desktop_links(&on(), None);
        assert!(old["adminUnlock"].is_null());
        assert_eq!(old["adminScreens"], "Admin screens need a passkey.");
    }

    #[test]
    fn leaves_out_what_it_does_not_know_and_gives_no_links_without_the_service() {
        let mut bare = on();
        bare["directOrigin"] = Value::Null;
        let r = remote_desktop_links(&bare, None);
        assert!(r["tailscale"].is_null() && r["throughPpm"].is_null());
        assert_eq!(
            remote_desktop_links(&json!({"supported": true, "service": "absent"}), Some("https://pc.example.com")),
            json!({"consoleHost": "absent", "tailscale": null, "throughPpm": null, "addDevice": null})
        );
        assert_eq!(remote_desktop_links(&json!({"supported": true, "service": "error"}), None)["consoleHost"], "error");
        assert_eq!(remote_desktop_links(&json!({"supported": false, "service": "absent"}), None)["consoleHost"], "unsupported");
    }

    #[test]
    fn never_carries_a_code_token_or_password() {
        let text = remote_desktop_links(&on(), Some("https://pc.example.com/?token=secret#code=7K3M9QXR2ABP")).to_string();
        assert!(!text.contains("secret") && !text.contains("7K3M9QXR2ABP"));
    }
}
