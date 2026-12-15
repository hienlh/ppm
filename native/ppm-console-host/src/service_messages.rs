//! Service to viewer: the JSON messages the service sends. Video and audio travel as their own
//! binary sealed kinds (`media_header`), not here.

use crate::handshake::Path;
use serde::Serialize;

/// What is on the console right now, as far as the viewer needs to know.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Surface {
    /// The signed-in user's normal desktop with nothing elevated in front.
    Desktop,
    Login,
    Lock,
    Uac,
    /// The Ctrl+Alt+Del screen.
    Cad,
    /// The normal desktop with a window above the user's integrity level showing.
    Elevated,
    /// Something else on the secure desktop (or the screen saver).
    Secure,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum BlockedReason {
    /// The relay never clicks or types on this surface: open the direct path (Tailscale).
    NeedsDirect,
    /// Control is off; the viewer turns it on with `control{enabled:true}`.
    ViewOnly,
    RateLimited,
    /// Clipboard only works on the normal desktop.
    NotDesktop,
    /// The service has no implementation of this on this machine.
    Unsupported,
    /// Relay only: this surface needs a fresh passkey confirmation first (`confirm-begin`).
    NeedsConfirm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ByeReason {
    Closed,
    /// Another viewer authenticated; one session at a time.
    Replaced,
    /// The eight-hour session cap or the resume window ran out.
    Expired,
    /// Someone turned the service off.
    Off,
    ServiceStopping,
    Protocol,
    AuthFailed,
    AuthUnknownCredential,
    AuthWrongPath,
    AuthOrigin,
    AuthRpId,
    AuthCounter,
    AuthSignature,
    AuthUserVerification,
    AuthChallenge,
    AuthBackupFlags,
    AuthInvalidResponse,
    AuthInvalidCode,
    /// Too many failures on this path; it is closed for a while.
    LockedOut,
    /// Every handshake slot is taken.
    Busy,
    /// The viewer speaks a protocol version the service does not.
    Version,
    Timeout,
    RelayDisabled,
    /// The relay peer is not the user signed in at the console.
    WrongUser,
    /// Nobody is signed in at the console (the sign-in screen, a disconnected console session, or
    /// Remote Desktop holding the user's session), so there is no one the relay could act for.
    NoConsoleUser,
    /// The relay was asked to bring the client user's session back to the console, and could not.
    ReclaimFailed,
}

/// What the relay client's own Windows user has that could be brought back to the console, sent with
/// `bye{no-console-user}` so the viewer knows whether to offer it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReclaimOffer {
    /// One session of this user, disconnected (a Remote Desktop connection took it and then closed).
    Disconnected,
    /// One session of this user, held by a Remote Desktop connection right now.
    Remote,
    /// No single session of this user to bring back (signed out, or more than one).
    None,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Display {
    /// The device name Windows reports (`\\.\DISPLAY1`), same ids as PPM's own viewer uses.
    pub id: String,
    pub label: String,
    pub primary: bool,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Caps {
    pub codecs: Vec<&'static str>,
    pub audio: bool,
    pub clipboard: bool,
    pub privacy: bool,
    pub sas: bool,
    /// The pictures can carry the console's mouse pointer, switched by `cursor{on}`.
    pub cursor: bool,
    /// The session may ask for a relay enrollment code (direct path only).
    pub enroll_code: bool,
    /// Actions on sensitive surfaces need a passkey confirmation each (the relay).
    pub confirm: bool,
    /// `lock` is offered: the service can lock the console. A capped session is answered
    /// `blocked{needs-direct}` all the same.
    pub lock: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QualityState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub percent: Option<u32>,
    pub fps: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "t", rename_all = "kebab-case")]
pub enum ServiceMsg {
    // In the clear.
    #[serde(rename_all = "camelCase")]
    Challenge {
        v: u32,
        service_eph: String,
        service_static: String,
        static_sig: String,
        nonce: String,
        /// Direct path: the service's own MagicDNS name and `https://<name>:<port>`. Relay: null,
        /// each relay passkey keeps the origin it was enrolled on.
        rp_id: Option<String>,
        origin: Option<String>,
        /// A session is already open; authenticating replaces it.
        active: bool,
        core_version: String,
    },
    Bye { reason: ByeReason },
    /// `bye{no-console-user}` on the relay, with what the client's own user could bring back.
    #[serde(rename = "bye")]
    ByeNoConsoleUser { reason: ByeReason, reclaim: ReclaimOffer },
    // Sealed, before the session.
    #[serde(rename_all = "camelCase")]
    EnrollOptions {
        service_proof: String,
        rp_id: String,
        rp_name: String,
        user_id: String,
        user_name: String,
        user_display_name: String,
        algs: Vec<i64>,
        timeout_ms: u32,
    },
    #[serde(rename_all = "camelCase")]
    Enrolled { cred_id: String },
    // Sealed, inside a session.
    #[serde(rename_all = "camelCase")]
    Session {
        session_id: String,
        path: Path,
        /// The first 8 characters of the id of the passkey that opened the session, as the log and
        /// the admin passkey list show it, so the viewer can tell the user which passkey this device
        /// uses. Not a secret.
        passkey_id: String,
        /// True when the service refuses input above the signed-in user's own privileges (the
        /// tunnel door unless an administrator gave it full rights).
        capped: bool,
        control: bool,
        displays: Vec<Display>,
        display: u16,
        caps: Caps,
        quality: QualityState,
        /// Unix milliseconds when the eight-hour cap ends the session.
        expires_at: u64,
        core_version: String,
        ui_version: Option<String>,
    },
    Displays { displays: Vec<Display>, display: u16 },
    Surface { kind: Surface, desktop: Option<String> },
    Blocked { reason: BlockedReason, surface: Surface },
    Control { enabled: bool },
    Quality(QualityState),
    Audio { on: bool },
    Privacy { on: bool },
    Cursor { on: bool },
    Clipboard { text: String },
    #[serde(rename_all = "camelCase")]
    Stats { fps: f32, kbps: u32, encoder: String, width: u32, height: u32, queue_ms: u32, dropped: u32 },
    #[serde(rename_all = "camelCase")]
    ResumeTicket { ticket_id: String, secret: String, expires_in_ms: u32 },
    #[serde(rename_all = "camelCase")]
    EnrollCode { code: String, path: Path, expires_at: u64 },
    Pong { n: u32 },
    /// Relay only, the answer to `enroll-code-request`: scan again, signing
    /// `enroll_code_challenge(th, sessionId, n, nonce)` within `windowMs`, and send it as
    /// `enroll-code-confirm` to get the code.
    #[serde(rename_all = "camelCase")]
    EnrollCodeChallenge { n: u32, nonce: String, window_ms: u32 },
    /// The challenge for one confirmation: sign `confirm_challenge(th, sessionId, surface, n, nonce)`.
    #[serde(rename_all = "camelCase")]
    ConfirmChallenge {
        n: u32,
        nonce: String,
        surface: Surface,
        window_ms: u32,
        /// On the normal desktop: the admin program the refused click aimed at (`taskmgr.exe`),
        /// for the viewer to show before the fingerprint. Null otherwise.
        process: Option<String>,
    },
    /// Input on `surface` is accepted until `untilMs` (Unix ms) or until the surface changes.
    #[serde(rename_all = "camelCase")]
    Confirmed { n: u32, surface: Surface, until_ms: u64 },
}

impl ServiceMsg {
    /// The relay's refusal when nobody is signed in at the console.
    pub fn no_console_user(reclaim: ReclaimOffer) -> Self {
        ServiceMsg::ByeNoConsoleUser { reason: ByeReason::NoConsoleUser, reclaim }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| r#"{"t":"bye","reason":"protocol"}"#.to_string())
    }

    /// The two messages ever sent in the clear.
    pub fn is_plaintext(&self) -> bool {
        matches!(self, ServiceMsg::Challenge { .. } | ServiceMsg::Bye { .. } | ServiceMsg::ByeNoConsoleUser { .. })
    }
}
