//! The tunnel door's settings (security design D19.2): what an administrator gives `set-tunnel`,
//! checked before anything is written, and the `config.yml` cloudflared runs from. The core only
//! writes these files on an admin command; it never starts or changes the tunnel service itself.

use serde::{Deserialize, Serialize};

/// Where cloudflared hands the tunnel's requests: the core's loopback-only door.
pub const DOOR_ADDR: &str = "127.0.0.1:8445";
/// The service cloudflared runs as; its SID is the only one let in at the door (D19.2, D19.3).
pub const TUNNEL_SERVICE_NAME: &str = "PPMConsoleHostTunnel";

/// What `set-tunnel` stores in `tunnel\tunnel.json` (the credentials live in a file of their own).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TunnelSettings {
    pub hostname: String,
    pub tunnel_id: String,
    /// PPM's own origins, the only pages allowed to frame the viewer on this door (D19.3).
    pub ppm_origins: Vec<String>,
    /// Full rights, as on Tailscale (D19.0). Off unless an admin turned it on.
    #[serde(default)]
    pub full: bool,
}

impl TunnelSettings {
    pub fn check(&self) -> Result<(), String> {
        check_hostname(&self.hostname)?;
        check_tunnel_id(&self.tunnel_id)?;
        if self.ppm_origins.len() > 8 {
            return Err("at most 8 PPM origins".into());
        }
        for o in &self.ppm_origins {
            check_origin(o)?;
        }
        Ok(())
    }

    pub fn origin(&self) -> String {
        format!("https://{}", self.hostname)
    }
}

/// A plain DNS name the owner controls. Not a Tailscale name (that is the direct door) and not a
/// quick tunnel's random name (it changes on every start, so passkeys enrolled under it die).
pub fn check_hostname(h: &str) -> Result<(), String> {
    dns_name(h)?;
    for refused in [".ts.net", ".trycloudflare.com"] {
        if h.ends_with(refused) {
            return Err(format!("{refused} names cannot be the tunnel door"));
        }
    }
    Ok(())
}

/// A lowercase DNS name with a domain: labels of letters, digits and inner hyphens.
fn dns_name(h: &str) -> Result<(), String> {
    if h.is_empty() || h.len() > 253 {
        return Err("hostname must be 1-253 characters".into());
    }
    if h.contains(':') || h.contains('/') {
        return Err("hostname only: no scheme, port or path".into());
    }
    let labels: Vec<&str> = h.split('.').collect();
    if labels.len() < 2 {
        return Err("hostname needs a domain (name.example.com)".into());
    }
    for l in &labels {
        let ok_chars = l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if l.is_empty() || l.len() > 63 || !ok_chars || l.starts_with('-') || l.ends_with('-') {
            return Err(format!("{h:?} is not a lowercase DNS name"));
        }
    }
    Ok(())
}

/// A tunnel id is the UUID cloudflared prints for a named tunnel.
pub fn check_tunnel_id(id: &str) -> Result<(), String> {
    let groups: Vec<&str> = id.split('-').collect();
    let lens = [8, 4, 4, 4, 12];
    let ok = groups.len() == 5 && groups.iter().zip(lens).all(|(g, n)| g.len() == n && g.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
    if ok { Ok(()) } else { Err("tunnel id must be a lowercase UUID".into()) }
}

/// `https://host` or `https://host:port`, nothing after it.
pub fn check_origin(o: &str) -> Result<(), String> {
    let rest = o.strip_prefix("https://").ok_or_else(|| format!("{o:?}: PPM origins must be https"))?;
    let (host, port) = match rest.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (rest, None),
    };
    if port.is_some_and(|p| p.is_empty() || p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit())) {
        return Err(format!("{o:?}: bad port"));
    }
    // Any DNS name, Tailscale's included: a PPM opened over Tailscale may frame the viewer.
    if host != "localhost" {
        dns_name(host).map_err(|_| format!("{o:?}: not an origin"))?;
    }
    Ok(())
}

/// The fields of a cloudflared credentials file the core checks. Nothing in it is ever logged.
#[derive(Deserialize)]
struct Credentials {
    #[serde(rename = "AccountTag")]
    account_tag: String,
    #[serde(rename = "TunnelSecret")]
    tunnel_secret: String,
    #[serde(rename = "TunnelID")]
    tunnel_id: String,
}

/// The credentials file belongs to this tunnel and is complete. Errors never quote its contents.
pub fn check_credentials(json: &[u8], tunnel_id: &str) -> Result<(), String> {
    if json.len() > 4096 {
        return Err("the credentials file is too large to be cloudflared's".into());
    }
    let c: Credentials = serde_json::from_slice(json).map_err(|_| "the credentials file is not cloudflared's tunnel credentials".to_string())?;
    if c.account_tag.is_empty() || c.tunnel_secret.len() < 32 {
        return Err("the credentials file is incomplete".into());
    }
    if !c.tunnel_id.eq_ignore_ascii_case(tunnel_id) {
        return Err("the credentials file is for another tunnel".into());
    }
    Ok(())
}

/// cloudflared's `config.yml`: exactly one rule, this hostname to the core's door, then 404 for
/// anything else, and no loosened `originRequest` (D19.2). Paths are single-quoted YAML scalars.
pub fn config_yml(s: &TunnelSettings, credentials_file: &str) -> String {
    let quoted = credentials_file.replace('\'', "''");
    format!(
        "tunnel: {id}\ncredentials-file: '{quoted}'\ningress:\n  - hostname: {host}\n    service: http://{DOOR_ADDR}\n  - service: http_status:404\n",
        id = s.tunnel_id,
        host = s.hostname
    )
}

/// The SID Windows gives a service (`NT SERVICE\<name>`): S-1-5-80 followed by the SHA-1 of the
/// upper-cased name in UTF-16LE, read as five little-endian numbers. Computed rather than looked
/// up, so a folder can be given to the tunnel service before that service exists.
pub fn service_sid(name: &str) -> String {
    use sha1::{Digest, Sha1};
    let utf16: Vec<u8> = name.to_uppercase().encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    let h = Sha1::digest(&utf16);
    let parts: Vec<String> = h.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]).to_string()).collect();
    format!("S-1-5-80-{}", parts.join("-"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> TunnelSettings {
        TunnelSettings { hostname: "console.example.com".into(), tunnel_id: "0f2b6a8e-3c4d-4e5f-8a9b-0c1d2e3f4a5b".into(), ppm_origins: vec!["https://ppm.example.com".into(), "https://hien-pc.tail1234.ts.net:3212".into()], full: false }
    }

    #[test]
    fn good_settings_pass_and_bad_hostnames_are_refused() {
        assert_eq!(settings().check(), Ok(()));
        for bad in ["", "localhost", "Console.example.com", "console.example.com:443", "https://console.example.com", "-a.example.com", "a..example.com", "hien-pc.tail1234.ts.net", "random-words.trycloudflare.com", "con sole.example.com"] {
            assert!(check_hostname(bad).is_err(), "{bad:?} accepted");
        }
        assert!(check_tunnel_id("0F2B6A8E-3C4D-4E5F-8A9B-0C1D2E3F4A5B").is_err(), "uppercase");
        assert!(check_tunnel_id("not-a-uuid").is_err());
        for bad in ["http://ppm.example.com", "https://ppm.example.com/", "https://ppm.example.com:x", "https://"] {
            assert!(check_origin(bad).is_err(), "{bad:?} accepted");
        }
        assert!(check_origin("https://localhost:5173").is_ok());
    }

    #[test]
    fn config_yml_has_one_rule_to_the_door_and_404_for_the_rest() {
        let y = config_yml(&settings(), r"C:\ProgramData\PPM Console Host\tunnel\credentials.json");
        assert_eq!(
            y,
            "tunnel: 0f2b6a8e-3c4d-4e5f-8a9b-0c1d2e3f4a5b\ncredentials-file: 'C:\\ProgramData\\PPM Console Host\\tunnel\\credentials.json'\ningress:\n  - hostname: console.example.com\n    service: http://127.0.0.1:8445\n  - service: http_status:404\n"
        );
        assert!(!y.contains("originRequest"));
    }

    #[test]
    fn credentials_must_belong_to_this_tunnel_and_errors_never_quote_them() {
        let id = "0f2b6a8e-3c4d-4e5f-8a9b-0c1d2e3f4a5b";
        let good = format!(r#"{{"AccountTag":"acct","TunnelSecret":"{}","TunnelID":"{id}","Endpoint":""}}"#, "s".repeat(44));
        assert_eq!(check_credentials(good.as_bytes(), id), Ok(()));
        let other = good.replace(id, "11111111-2222-3333-4444-555555555555");
        let e = check_credentials(other.as_bytes(), id).unwrap_err();
        assert!(!e.contains("ssss") && !e.contains("acct"), "{e}");
        assert!(check_credentials(b"{}", id).is_err());
        assert!(check_credentials(br#"{"AccountTag":"a","TunnelSecret":"short","TunnelID":"x"}"#, id).is_err());
    }

    #[test]
    fn service_sids_match_windows() {
        // TrustedInstaller's SID, as every Windows install shows it.
        assert_eq!(service_sid("TrustedInstaller"), "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464");
        // What packaging\windows\tunnel-common.ps1 computes for the same name: the core and the
        // installer must name the same SID, or the core would refuse the tunnel service it installed.
        assert_eq!(service_sid(TUNNEL_SERVICE_NAME), "S-1-5-80-1189775364-315586925-3915927519-3415809702-2532246178");
        assert_eq!(service_sid("ppmconsolehosttunnel"), service_sid(TUNNEL_SERVICE_NAME), "case does not matter");
    }

    #[test]
    fn settings_round_trip_with_full_off_by_default() {
        let s: TunnelSettings = serde_json::from_str(r#"{"hostname":"console.example.com","tunnelId":"0f2b6a8e-3c4d-4e5f-8a9b-0c1d2e3f4a5b","ppmOrigins":[]}"#).unwrap();
        assert!(!s.full);
        assert_eq!(s.origin(), "https://console.example.com");
    }
}
