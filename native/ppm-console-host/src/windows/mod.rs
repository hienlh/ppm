//! Everything that needs Win32. The service half (`service`, `worker_link`, `net`, `viewer`,
//! `hub`, `sas`, `tailscale_pipe`) runs in session 0; the worker half (`worker`, `desktop`,
//! `capture`, `cursor`, `input`) runs inside the console session. `session`, `pipes` and `log` serve both.

pub mod admin_pipe;
pub mod audio_capture;
pub mod capture;
pub mod clipboard;
pub mod console_reclaim;
pub mod cursor;
pub mod desktop;
pub mod dev_mode;
pub mod folder_trust;
pub mod h264_mft;
pub mod hub;
pub mod hub_screen;
pub mod input;
pub mod launcher;
pub mod log;
pub mod net;
pub mod pipes;
pub mod privacy;
pub mod reclaim_lock;
pub mod relay_pipe;
pub mod sas;
pub mod service;
pub mod session;
pub mod tailscale_pipe;
pub mod tunnel_files;
pub mod tunnel_listener;
pub mod worker;
pub mod worker_link;
pub mod ws_link;
