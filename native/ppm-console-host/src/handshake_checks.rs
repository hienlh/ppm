//! Small checks the handshake leans on: where a relay passkey may be enrolled, base64url fields,
//! and resume tickets.

use crate::handshake::Path;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;

/// Hosts whose name changes every time (a quick tunnel): a passkey enrolled there is lost the next
/// time PPM restarts, so enrollment is refused with a reason instead.
const UNSTABLE_HOST_SUFFIXES: &[&str] = &[".trycloudflare.com"];

pub fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn unb64(s: &str) -> Result<Vec<u8>, String> {
    URL_SAFE_NO_PAD.decode(s).map_err(|_| "bad base64url".to_string())
}

/// Checks the `rpId` and `origin` a relay viewer states for itself: HTTPS, a host that is the RP id
/// or below it, a stable name. Returns the pair to enroll under.
pub fn relay_enrollment_origin(rp_id: Option<&str>, origin: Option<&str>) -> Result<(String, String), String> {
    let (Some(rp_id), Some(origin)) = (rp_id, origin) else {
        return Err("the relay viewer must state its rpId and origin".into());
    };
    let rp_id = rp_id.to_ascii_lowercase();
    let Some(rest) = origin.strip_prefix("https://") else {
        return Err("the relay needs PPM on HTTPS: WebAuthn does not work over plain HTTP".into());
    };
    if rest.contains('/') || rest.contains('@') || rest.is_empty() {
        return Err("origin must be scheme, host and optional port only".into());
    }
    let host = match rest.rsplit_once(':') {
        Some((h, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => h,
        Some(_) => return Err("origin has a malformed port".into()),
        None => rest,
    }
    .to_ascii_lowercase();
    let host_ok = host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
    if !host_ok || !rp_id.contains('.') || !(host == rp_id || host.ends_with(&format!(".{rp_id}"))) {
        return Err(format!("origin {origin} does not belong to rpId {rp_id}"));
    }
    if UNSTABLE_HOST_SUFFIXES.iter().any(|s| host.ends_with(s)) {
        return Err("a quick tunnel's name changes on every restart: set up a stable domain first".into());
    }
    Ok((rp_id, format!("https://{rest}").to_ascii_lowercase()))
}

/// A one-time pass to rejoin a session within 60 seconds without scanning again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeTicket {
    pub id: String,
    pub secret: [u8; 32],
    pub session_id: String,
    pub path: Path,
    pub credential_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stable_https_name_under_the_rp_id_is_accepted() {
        assert_eq!(
            relay_enrollment_origin(Some("ppm.example.com"), Some("https://ppm.example.com")).unwrap(),
            ("ppm.example.com".into(), "https://ppm.example.com".into())
        );
        assert!(relay_enrollment_origin(Some("example.com"), Some("https://ppm.example.com:8443")).is_ok());
        assert!(relay_enrollment_origin(Some("ppm.tail1234.ts.net"), Some("https://ppm.tail1234.ts.net")).is_ok());
    }

    #[test]
    fn plain_http_quick_tunnels_and_mismatches_are_refused() {
        for (rp, origin) in [
            ("ppm.example.com", "http://ppm.example.com"),
            ("abc-def.trycloudflare.com", "https://abc-def.trycloudflare.com"),
            ("example.com", "https://evil-example.com"),
            ("ppm.example.com", "https://ppm.example.com/path"),
            ("ppm.example.com", "https://user@ppm.example.com"),
            ("ppm.example.com", "https://ppm.example.com:"),
            ("localhost", "https://localhost"),
        ] {
            assert!(relay_enrollment_origin(Some(rp), Some(origin)).is_err(), "{rp} {origin}");
        }
        assert!(relay_enrollment_origin(None, Some("https://ppm.example.com")).is_err());
    }
}
