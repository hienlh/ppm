//! Viewer to service: the closed list of JSON messages the service accepts, and the checks each one
//! passes before anything acts on it. A message that fails is a protocol error: the connection is
//! closed, never partly applied. `protocol/PROTOCOL.md` lists the same messages for the viewer.

use crate::handshake::Path;
use serde::Deserialize;

const MAX_TEXT_CHARS: usize = 256;
const MAX_KEY_CODE: usize = 32;
const MAX_WHEEL: f64 = 12_000.0;
const MAX_B64_FIELD: usize = 8192;
const MAX_DEVICE_NAME: usize = 64;
const MAX_DISPLAY_ID: usize = 128;
/// Clipboard text, D13: one megabyte of UTF-8.
pub const MAX_CLIPBOARD_BYTES: usize = 1024 * 1024;
/// Every viewer message except `clipboard` must fit in this once decrypted.
pub const MAX_COMMAND_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Button {
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QualityTier {
    Best,
    Balanced,
    Low,
}

/// Pointer coordinates are fractions (0..1) of the display the viewer is showing.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "k", rename_all = "kebab-case", deny_unknown_fields)]
pub enum InputEvent {
    Pointer {
        x: f64,
        y: f64,
        #[serde(default)]
        button: Option<Button>,
        #[serde(default)]
        down: Option<bool>,
    },
    Wheel {
        dy: f64,
        #[serde(default)]
        dx: f64,
    },
    Key { code: String, down: bool },
    Text { text: String },
    ReleaseAll {},
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "t", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ViewerMsg {
    // In the clear: the first frame of every connection.
    #[serde(rename_all = "camelCase")]
    Hello {
        v: u32,
        path: Path,
        client_eph: String,
        /// Relay only, sent after a `bye{no-console-user}` offered it: the viewer means to bring
        /// its user's session back to the console. Only says what the next sealed message will be;
        /// the act itself waits for that message, which the relay cannot forge.
        #[serde(default)]
        reclaim: bool,
    },
    // Sealed, before the session.
    #[serde(rename_all = "camelCase")]
    Auth {
        cred_id: String,
        authenticator_data: String,
        #[serde(rename = "clientDataJSON")]
        client_data_json: String,
        signature: String,
    },
    #[serde(rename_all = "camelCase")]
    EnrollBegin {
        code_proof: String,
        #[serde(default)]
        rp_id: Option<String>,
        #[serde(default)]
        origin: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    EnrollFinish {
        cred_id: String,
        authenticator_data: String,
        #[serde(rename = "clientDataJSON")]
        client_data_json: String,
        alg: i64,
        public_key: String,
        #[serde(default)]
        name: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Resume { ticket_id: String, proof: String },
    // Sealed, inside a session.
    Input { e: InputEvent },
    Sas {},
    /// Lock the console now (Windows' lock screen), as Win+L would; Windows ignores a simulated Win+L.
    Lock {},
    Control { enabled: bool },
    Quality {
        #[serde(default)]
        tier: Option<QualityTier>,
        #[serde(default)]
        percent: Option<u32>,
        #[serde(default)]
        fps: Option<u32>,
    },
    Display { id: String },
    Audio { on: bool },
    Clipboard { text: String },
    ClipboardPull {},
    Privacy { on: bool },
    /// Draw the console's mouse pointer into the pictures (on unless a viewer asks otherwise).
    Cursor { on: bool },
    Ack { seq: u32 },
    Keyframe {},
    Ping { n: u32 },
    /// Relay only, the first sealed message after a `hello{reclaim:true}` sign-in: bring the
    /// client user's session back to the console now. Meaningless inside a session.
    Reclaim {},
    /// Ask for a relay enrollment code. Answered with the code on the direct path, and on the relay
    /// with `enroll-code-challenge`: the code comes only after a fresh scan (`enroll-code-confirm`).
    EnrollCodeRequest { #[serde(default)] path: Option<Path> },
    /// Relay only: the passkey assertion over `enroll_code_challenge(th, sessionId, n, nonce)`.
    #[serde(rename_all = "camelCase")]
    EnrollCodeConfirm {
        n: u32,
        cred_id: String,
        authenticator_data: String,
        #[serde(rename = "clientDataJSON")]
        client_data_json: String,
        signature: String,
    },
    /// Relay only: ask for a confirmation challenge for the surface on screen now.
    ConfirmBegin {},
    /// Relay only: the passkey assertion over that challenge.
    #[serde(rename_all = "camelCase")]
    Confirm {
        n: u32,
        cred_id: String,
        authenticator_data: String,
        #[serde(rename = "clientDataJSON")]
        client_data_json: String,
        signature: String,
    },
}

fn b64_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_B64_FIELD && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn check_input(e: &InputEvent) -> Result<(), String> {
    match e {
        InputEvent::Pointer { x, y, button, down } => {
            let in_range = |v: &f64| v.is_finite() && (0.0..=1.0).contains(v);
            if !in_range(x) || !in_range(y) {
                return Err("pointer outside the frame".into());
            }
            if button.is_some() != down.is_some() {
                return Err("button and down go together".into());
            }
        }
        InputEvent::Wheel { dy, dx } => {
            let ok = |v: &f64| v.is_finite() && v.abs() <= MAX_WHEEL;
            if !ok(dy) || !ok(dx) {
                return Err("wheel out of range".into());
            }
        }
        InputEvent::Key { code, .. } => {
            if code.is_empty() || code.len() > MAX_KEY_CODE || !code.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return Err("bad key code".into());
            }
        }
        InputEvent::Text { text } => {
            if text.is_empty() || text.chars().count() > MAX_TEXT_CHARS {
                return Err("text must be 1-256 characters".into());
            }
            if text.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
                return Err("control characters are not typed".into());
            }
        }
        InputEvent::ReleaseAll {} => {}
    }
    Ok(())
}

fn validate(msg: &ViewerMsg) -> Result<(), String> {
    let all_b64 = |fields: &[&String]| fields.iter().all(|f| b64_ok(f));
    match msg {
        ViewerMsg::Hello { client_eph, .. } if !b64_ok(client_eph) => Err("clientEph is not base64url".into()),
        ViewerMsg::Hello { path, reclaim: true, .. } if *path != Path::Relay => Err("only the relay brings a session back".into()),
        ViewerMsg::Auth { cred_id, authenticator_data, client_data_json, signature }
            if !all_b64(&[cred_id, authenticator_data, client_data_json, signature]) => Err("auth fields must be base64url".into()),
        ViewerMsg::EnrollBegin { code_proof, rp_id, origin } => {
            if !b64_ok(code_proof) {
                return Err("codeProof is not base64url".into());
            }
            let too_long = |s: &Option<String>| s.as_ref().is_some_and(|s| s.is_empty() || s.len() > 253);
            if too_long(rp_id) || too_long(origin) { Err("rpId/origin length".into()) } else { Ok(()) }
        }
        ViewerMsg::EnrollFinish { cred_id, authenticator_data, client_data_json, public_key, name, .. } => {
            if !all_b64(&[cred_id, authenticator_data, client_data_json, public_key]) {
                return Err("enroll-finish fields must be base64url".into());
            }
            match name {
                Some(n) if n.is_empty() || n.chars().count() > MAX_DEVICE_NAME || n.chars().any(char::is_control) => Err("bad device name".into()),
                _ => Ok(()),
            }
        }
        ViewerMsg::Resume { ticket_id, proof } if !all_b64(&[ticket_id, proof]) => Err("resume fields must be base64url".into()),
        ViewerMsg::Confirm { cred_id, authenticator_data, client_data_json, signature, .. }
            if !all_b64(&[cred_id, authenticator_data, client_data_json, signature]) => Err("confirm fields must be base64url".into()),
        ViewerMsg::EnrollCodeConfirm { cred_id, authenticator_data, client_data_json, signature, .. }
            if !all_b64(&[cred_id, authenticator_data, client_data_json, signature]) => Err("enroll-code-confirm fields must be base64url".into()),
        ViewerMsg::Input { e } => check_input(e),
        ViewerMsg::Quality { tier, percent, fps } => {
            if tier.is_some() == percent.is_some() {
                return Err("quality takes exactly one of tier or percent".into());
            }
            if percent.is_some_and(|p| !(10..=2000).contains(&p)) || fps.is_some_and(|f| !(5..=120).contains(&f)) {
                return Err("quality out of range".into());
            }
            Ok(())
        }
        ViewerMsg::Display { id } if id.is_empty() || id.len() > MAX_DISPLAY_ID => Err("bad display id".into()),
        ViewerMsg::Clipboard { text } if text.len() > MAX_CLIPBOARD_BYTES => Err("clipboard over 1 MB".into()),
        _ => Ok(()),
    }
}

/// Parses one decrypted control frame (or the plaintext `hello`).
pub fn parse_viewer(json: &[u8]) -> Result<ViewerMsg, String> {
    if json.len() > MAX_CLIPBOARD_BYTES + 1024 {
        return Err("message too large".into());
    }
    let msg: ViewerMsg = serde_json::from_slice(json).map_err(|e| format!("bad message: {e}"))?;
    if !matches!(msg, ViewerMsg::Clipboard { .. }) && json.len() > MAX_COMMAND_BYTES {
        return Err("message too large".into());
    }
    validate(&msg)?;
    Ok(msg)
}

impl ViewerMsg {
    /// Allowed before the viewer is authenticated (besides `hello`, which only comes in the clear).
    pub fn is_pre_session(&self) -> bool {
        matches!(self, ViewerMsg::Auth { .. } | ViewerMsg::EnrollBegin { .. } | ViewerMsg::EnrollFinish { .. } | ViewerMsg::Resume { .. })
    }

    /// Key-up, button-up and release-all are never dropped by a rate limit or a view-only switch
    /// that flipped mid-gesture, so nothing stays held down on the host.
    pub fn is_release(&self) -> bool {
        matches!(
            self,
            ViewerMsg::Input { e: InputEvent::Key { down: false, .. } | InputEvent::Pointer { down: Some(false), .. } | InputEvent::ReleaseAll {} }
        )
    }
}
