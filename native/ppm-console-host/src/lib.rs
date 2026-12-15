//! PPM Console Host spike.
//!
//! A LocalSystem service that, for the session shown on the machine's own console, captures and
//! clicks the screens PPM's normal remote desktop cannot reach: the sign-in screen, the lock
//! screen, the UAC prompt, the Ctrl+Alt+Del screen and windows running as administrator.
//!
//! Scope is view and click only. The spike never changes which session owns the console, never
//! turns a display on or off, and never writes the registry while it runs; `tests/forbidden_calls.rs`
//! scans this crate's source to keep it that way.
//!
//! The modules here are platform-independent and unit-tested on a developer machine. Everything
//! that needs Win32 lives under `windows/` and is only proven by running the installed service.

pub mod annexb;
pub mod audio_feed;
pub mod audio_frames;
pub mod config;
pub mod control_api;
pub mod auth_failure;
pub mod credential_store;
pub mod cursor_overlay;
pub mod dev_screen;
pub mod displays;
pub mod enroll_codes;
pub mod enroll_qr;
pub mod expiry;
pub mod frame_link;
pub mod gatekeeper;
pub mod handshake;
pub mod handshake_checks;
pub mod handshake_server;
pub mod http;
pub mod input_approval;
pub mod limits;
pub mod media_header;
pub mod nv12;
pub mod opus_encoder;
pub mod picture_encoder;
pub mod launcher_state;
pub mod lifecycle;
pub mod log_rotation;
pub mod path_lockout;
pub mod peer;
pub mod protocol;
pub mod quality;
pub mod reclaim;
pub mod relay_framing;
pub mod sealed_frame;
pub mod service_messages;
pub mod session_loop;
pub mod session_minute_stats;
pub mod session_policy;
pub mod signed_package;
pub mod staging;
pub mod surface;
pub mod tailscale_api;
pub mod tunnel_config;
pub mod tunnel_door;
pub mod video_feed;
pub mod video_pacer;
pub mod ui_package;
pub mod viewer_messages;
pub mod vk_map;
pub mod webauthn_verify;
pub mod wire;

#[cfg(windows)]
pub mod windows;
