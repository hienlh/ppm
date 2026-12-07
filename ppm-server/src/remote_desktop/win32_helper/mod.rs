//! The Windows Remote Desktop headless helper (`src/services/remote-desktop/win32-helper/`): a few
//! SYSTEM Task Scheduler tasks, installed through one administrator prompt, that bring PPM's
//! disconnected session back to the console and switch a pinned virtual display driver on and off,
//! behind a safety net. See `docs/design/g7-win-helper.md`.

// Only Windows reads the mode chooser and the monitor count (through `RealWindowsHost`).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) mod display_mode;
pub(crate) mod lease;
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) mod monitor_count;
pub(crate) mod paths;
pub(crate) mod plan;
pub(crate) mod ps_text;
pub(crate) mod rescue_notice;
pub(crate) mod scripts;
pub(crate) mod service;
pub(crate) mod system;

#[cfg(test)]
mod tests;
