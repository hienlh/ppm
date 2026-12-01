//! The narrow API between the viewer page and the service, over one WebSocket (`/ws`).
//!
//! This is the whole outside surface of the privileged binary besides the `off` pipe: text
//! messages are JSON with a `t` tag, binary messages are JPEG frames of the served surface.
//! Every client message is validated here before anything acts on it; a message that fails
//! validation is dropped, never partially applied.

use serde::{Deserialize, Serialize};

/// Bumped on any incompatible change to these messages, so PPM can tell which service it talks to.
pub const PROTOCOL_VERSION: u32 = 1;
const MAX_TEXT_CHARS: usize = 256;
const MAX_CODE_CHARS: usize = 32;
const MAX_WHEEL: f64 = 12_000.0;
const MAX_CLIENT_MESSAGE_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Button {
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaptureMethod {
    Gdi,
    Dxgi,
}

/// Pointer, wheel and keyboard input after validation. `x`/`y` are fractions (0..1) of the last
/// frame the client saw.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase")]
pub enum InputEvent {
    Pointer { x: f64, y: f64, button: Option<Button>, down: Option<bool> },
    Wheel { dy: f64 },
    Key { code: String, down: bool },
    Text { text: String },
    ReleaseAll,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase", deny_unknown_fields)]
pub enum ClientMsg {
    Auth { code: String },
    Pointer {
        x: f64,
        y: f64,
        #[serde(default)]
        button: Option<Button>,
        #[serde(default)]
        down: Option<bool>,
    },
    Wheel { dy: f64 },
    Key { code: String, down: bool },
    Text { text: String },
    ReleaseAll {},
    Sas {},
    Capture { method: CaptureMethod },
}

pub fn parse_client(text: &str) -> Result<ClientMsg, String> {
    if text.len() > MAX_CLIENT_MESSAGE_BYTES {
        return Err("message too large".into());
    }
    let msg: ClientMsg = serde_json::from_str(text).map_err(|e| format!("bad message: {e}"))?;
    validate(&msg)?;
    Ok(msg)
}

fn validate(msg: &ClientMsg) -> Result<(), String> {
    match msg {
        ClientMsg::Pointer { x, y, button, down } => {
            let in_range = |v: &f64| v.is_finite() && (0.0..=1.0).contains(v);
            if !in_range(x) || !in_range(y) {
                return Err("pointer outside the frame".into());
            }
            if button.is_some() != down.is_some() {
                return Err("button and down go together".into());
            }
        }
        ClientMsg::Wheel { dy } => {
            if !dy.is_finite() || dy.abs() > MAX_WHEEL {
                return Err("wheel out of range".into());
            }
        }
        ClientMsg::Key { code, .. } => {
            let ok = !code.is_empty() && code.len() <= MAX_CODE_CHARS && code.bytes().all(|b| b.is_ascii_alphanumeric());
            if !ok {
                return Err("bad key code".into());
            }
        }
        ClientMsg::Text { text } => {
            if text.is_empty() || text.chars().count() > MAX_TEXT_CHARS {
                return Err("text must be 1-256 characters".into());
            }
            if text.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
                return Err("control characters are not typed".into());
            }
        }
        ClientMsg::Auth { .. } | ClientMsg::ReleaseAll {} | ClientMsg::Sas {} | ClientMsg::Capture { .. } => {}
    }
    Ok(())
}

impl ClientMsg {
    /// A key-up, a button-up or release-all: these are never dropped by the rate limit.
    pub fn is_release(&self) -> bool {
        matches!(
            self,
            ClientMsg::Key { down: false, .. } | ClientMsg::Pointer { down: Some(false), .. } | ClientMsg::ReleaseAll {}
        )
    }

    /// The input part of a message, if it is input.
    pub fn as_input(&self) -> Option<InputEvent> {
        Some(match self {
            ClientMsg::Pointer { x, y, button, down } => InputEvent::Pointer { x: *x, y: *y, button: *button, down: *down },
            ClientMsg::Wheel { dy } => InputEvent::Wheel { dy: *dy },
            ClientMsg::Key { code, down } => InputEvent::Key { code: code.clone(), down: *down },
            ClientMsg::Text { text } => InputEvent::Text { text: text.clone() },
            ClientMsg::ReleaseAll {} => InputEvent::ReleaseAll,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "t", rename_all = "camelCase")]
pub enum ServerMsg {
    #[serde(rename_all = "camelCase")]
    Hello { protocol: u32, version: String, run_ends_at: u64, expires_at: u64 },
    #[serde(rename_all = "camelCase")]
    Authed { capture: CaptureMethod },
    #[serde(rename_all = "camelCase")]
    Surface { kind: String, desktop: Option<String> },
    #[serde(rename_all = "camelCase")]
    Capture { method: CaptureMethod, width: u32, height: u32, error: Option<String> },
    Error { message: String },
    Bye { reason: String },
}

impl ServerMsg {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| r#"{"t":"error","message":"encode"}"#.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_each_message_kind() {
        assert_eq!(parse_client(r#"{"t":"auth","code":"abc"}"#).unwrap(), ClientMsg::Auth { code: "abc".into() });
        assert!(matches!(parse_client(r#"{"t":"pointer","x":0.5,"y":1}"#).unwrap(), ClientMsg::Pointer { .. }));
        assert!(parse_client(r#"{"t":"pointer","x":0.5,"y":0.5,"button":"left","down":true}"#).is_ok());
        assert!(parse_client(r#"{"t":"wheel","dy":-120}"#).is_ok());
        assert!(parse_client(r#"{"t":"key","code":"KeyA","down":false}"#).is_ok());
        assert!(parse_client(r#"{"t":"text","text":"xin chào\n"}"#).is_ok());
        assert_eq!(parse_client(r#"{"t":"releaseAll"}"#).unwrap(), ClientMsg::ReleaseAll {});
        assert_eq!(parse_client(r#"{"t":"sas"}"#).unwrap(), ClientMsg::Sas {});
        assert!(parse_client(r#"{"t":"capture","method":"dxgi"}"#).is_ok());
    }

    #[test]
    fn rejects_anything_outside_the_closed_list() {
        for bad in [
            r#"{"t":"shell","cmd":"whoami"}"#,
            r#"{"t":"clipboard","text":"x"}"#,
            r#"{"t":"pointer","x":1.5,"y":0}"#,
            r#"{"t":"pointer","x":"NaN","y":0}"#,
            r#"{"t":"pointer","x":0,"y":0,"button":"left"}"#,
            r#"{"t":"pointer","x":0,"y":0,"button":"middle","down":true}"#,
            r#"{"t":"wheel","dy":1e9}"#,
            r#"{"t":"key","code":"Key A","down":true}"#,
            r#"{"t":"key","code":"","down":true}"#,
            r#"{"t":"text","text":""}"#,
            r#"{"t":"text","text":"\u0003"}"#,
            r#"{"t":"sas","extra":1}"#,
            r#"{"t":"capture","method":"ffmpeg"}"#,
        ] {
            assert!(parse_client(bad).is_err(), "accepted {bad}");
        }
        let long = format!(r#"{{"t":"text","text":"{}"}}"#, "a".repeat(257));
        assert!(parse_client(&long).is_err());
        let huge = format!(r#"{{"t":"auth","code":"{}"}}"#, "a".repeat(5000));
        assert!(parse_client(&huge).is_err());
    }

    #[test]
    fn releases_are_recognised() {
        assert!(parse_client(r#"{"t":"key","code":"KeyA","down":false}"#).unwrap().is_release());
        assert!(parse_client(r#"{"t":"pointer","x":0,"y":0,"button":"left","down":false}"#).unwrap().is_release());
        assert!(ClientMsg::ReleaseAll {}.is_release());
        assert!(!parse_client(r#"{"t":"key","code":"KeyA","down":true}"#).unwrap().is_release());
        assert!(!parse_client(r#"{"t":"pointer","x":0,"y":0}"#).unwrap().is_release());
    }

    #[test]
    fn only_input_messages_become_input() {
        assert!(ClientMsg::Sas {}.as_input().is_none());
        assert!(ClientMsg::Auth { code: "x".into() }.as_input().is_none());
        assert_eq!(ClientMsg::ReleaseAll {}.as_input(), Some(InputEvent::ReleaseAll));
    }

    #[test]
    fn server_messages_are_tagged_camel_case() {
        let hello = ServerMsg::Hello { protocol: 1, version: "0.1.0".into(), run_ends_at: 5, expires_at: 9 }.to_json();
        assert_eq!(hello, r#"{"t":"hello","protocol":1,"version":"0.1.0","runEndsAt":5,"expiresAt":9}"#);
    }
}
