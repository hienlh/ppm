//! Windows `gdigrab` ffmpeg capture input builder and Windows capture failure explanations
//! (`remote-desktop-capture-input.ts` gdigrab path + `remote-desktop-capture-error.ts`).

use super::{
    host::RemoteDisplay,
    quality::{CaptureInput, CaptureRect, QualityPreset},
    win32_session::{WindowsConnectState, WindowsSessionInfo},
};
use regex::Regex;
use std::sync::OnceLock;

/// Said when the session is known to be disconnected: what happened, and the way back from a phone.
pub(crate) const SESSION_DISCONNECTED_MESSAGE: &str = "Your Windows session is disconnected — usually because a Remote \
Desktop (RDP) app was closed — so there is nothing on its screen to capture. To bring it back: close \
this viewer and open Remote Desktop again, then tap \"Bring session back\" in the checklist (or sign \
in at the PC, or connect with TeamViewer; reopening RDP helps only while it stays open).";

/// Build a `CaptureInput::GdiGrab` from an optional selected display, matching
/// `remote-desktop-capture.ts` (`width > 0 && height > 0 ? rect : null`) and
/// `captureInputForPlatform("win32", ...)`.
pub(crate) fn gdigrab_capture_input(display: Option<&RemoteDisplay>) -> CaptureInput {
    let rect = display
        .filter(|d| d.width > 0 && d.height > 0)
        .map(|d| CaptureRect {
            x: d.x,
            y: d.y,
            width: d.width,
            height: d.height,
        });
    CaptureInput::GdiGrab { rect }
}

/// ffmpeg input args from `-f gdigrab` through `-i desktop` (`captureInputArgs` gdigrab branch).
pub(crate) fn gdigrab_input_args(
    rect: Option<&CaptureRect>,
    preset: &QualityPreset,
    draw_mouse: bool,
) -> Vec<String> {
    let fps = preset.fps.to_string();
    let mouse = if draw_mouse { "1" } else { "0" };
    let mut args = vec![
        "-f".into(),
        "gdigrab".into(),
        "-draw_mouse".into(),
        mouse.into(),
        "-framerate".into(),
        fps,
    ];
    if let Some(r) = rect {
        args.extend([
            "-offset_x".into(),
            r.x.to_string(),
            "-offset_y".into(),
            r.y.to_string(),
            "-video_size".into(),
            format!("{}x{}", r.width, r.height),
        ]);
    }
    args.extend(["-i".into(), "desktop".into()]);
    args
}

fn refused_capture_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\berror 5\)|access is denied|does not contain any stream").unwrap()
    })
}

fn dxgi_output_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)enumerate DXGI output").unwrap())
}

/// Pure Windows capture failure explanation (`explainCaptureFailure("win32", reason, session)`).
pub(crate) fn explain_win32_capture_failure(
    reason: &str,
    session: Option<&WindowsSessionInfo>,
) -> String {
    if session.is_some_and(|s| s.state == WindowsConnectState::Disconnected) {
        return format!("{SESSION_DISCONNECTED_MESSAGE} ({reason})");
    }
    if refused_capture_regex().is_match(reason) {
        return format!(
            "Windows refused the screen capture. This happens when the Windows session is \
             disconnected (a Remote Desktop window was closed) or the screen is locked. \
             Bring the session back to the PC's screen and try again. ({reason})"
        );
    }
    if dxgi_output_regex().is_match(reason) {
        return format!(
            "Windows has no display to capture: no monitor is plugged in. Plug in a monitor or a \
             dummy plug, or turn on a virtual display. ({reason})"
        );
    }
    format!("Capture failed: {reason}")
}

/// Reads the live Windows session state first, then formats the failure for the viewer.
#[cfg(windows)]
pub(crate) fn explain_current_capture_failure(reason: &str) -> String {
    let session = super::win32_session::read_windows_session();
    explain_win32_capture_failure(reason, session.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_desktop::quality::{build_capture_args, DEFAULT_FPS};

    fn default_preset() -> QualityPreset {
        QualityPreset {
            fps: DEFAULT_FPS,
            bitrate: "1M".into(),
        }
    }

    #[test]
    fn gdigrab_whole_desktop_capture_args_match_ts_oracle() {
        let input = gdigrab_capture_input(None);
        let args = build_capture_args("libx264", &input, &default_preset(), true, None);

        let idx_f = args.iter().position(|a| a == "-f").unwrap();
        assert_eq!(args[idx_f + 1], "gdigrab");
        let idx_mouse = args.iter().position(|a| a == "-draw_mouse").unwrap();
        assert_eq!(args[idx_mouse + 1], "1");
        let idx_fps = args.iter().position(|a| a == "-framerate").unwrap();
        assert_eq!(args[idx_fps + 1], "30");
        let idx_i = args.iter().position(|a| a == "-i").unwrap();
        assert_eq!(args[idx_i + 1], "desktop");
        assert!(!args.iter().any(|a| a == "-offset_x"));
        assert!(!args.iter().any(|a| a == "-offset_y"));
        assert!(!args.iter().any(|a| a == "-video_size"));
        // gdigrab has no scale or fps filter; empty `-vf` must never appear.
        assert!(!args.iter().any(|a| a == "-vf"));
        let idx_bf = args.iter().position(|a| a == "-bf").unwrap();
        assert_eq!(args[idx_bf + 1], "0");
        let idx_nb = args.iter().position(|a| a == "-fflags").unwrap();
        assert_eq!(args[idx_nb + 1], "nobuffer");
        let idx_fp = args.iter().position(|a| a == "-flush_packets").unwrap();
        assert_eq!(args[idx_fp + 1], "1");
        assert_eq!(&args[args.len() - 3..], ["-f", "h264", "pipe:1"]);
    }

    #[test]
    fn gdigrab_selected_monitor_puts_signed_offsets_and_size_before_input() {
        let display = RemoteDisplay {
            id: r"\\.\DISPLAY2".into(),
            label: "Display 2".into(),
            primary: false,
            x: -1920,
            y: -240,
            width: 1920,
            height: 1080,
            capture_index: 1,
        };
        let input = gdigrab_capture_input(Some(&display));
        let args = build_capture_args("libx264", &input, &default_preset(), true, None);
        let idx_i = args.iter().position(|a| a == "-i").unwrap();
        let before_i = &args[..idx_i];
        let idx_ox = before_i.iter().position(|a| a == "-offset_x").unwrap();
        assert_eq!(
            &before_i[idx_ox..],
            [
                "-offset_x",
                "-1920",
                "-offset_y",
                "-240",
                "-video_size",
                "1920x1080",
            ]
        );
        assert_eq!(args[idx_i + 1], "desktop");
    }

    #[test]
    fn gdigrab_ignores_zero_sized_display_and_toggles_cursor_and_rtsp_output() {
        let zero = RemoteDisplay {
            id: r"\\.\DISPLAY1".into(),
            label: "Display 1".into(),
            primary: true,
            x: 0,
            y: 0,
            width: 0,
            height: 0,
            capture_index: 0,
        };
        let input = gdigrab_capture_input(Some(&zero));
        let hidden = build_capture_args("h264_nvenc", &input, &default_preset(), false, None);
        assert!(!hidden.iter().any(|a| a == "-video_size"));
        assert!(!hidden.iter().any(|a| a == "-capture_cursor"));
        let idx_mouse = hidden.iter().position(|a| a == "-draw_mouse").unwrap();
        assert_eq!(hidden[idx_mouse + 1], "0");
        assert!(hidden.iter().any(|a| a == "h264_nvenc"));
        assert!(!hidden.iter().any(|a| a == "libx264"));

        let rtsp_url = "rtsp://127.0.0.1:8554/sdeadbeef";
        let rtsp = build_capture_args(
            "h264_nvenc",
            &input,
            &default_preset(),
            false,
            Some(rtsp_url),
        );
        assert_eq!(&rtsp[..rtsp.len() - 5], &hidden[..hidden.len() - 3]);
        assert_eq!(
            &rtsp[rtsp.len() - 5..],
            ["-f", "rtsp", "-rtsp_transport", "tcp", rtsp_url]
        );
    }

    #[test]
    fn explain_win32_capture_failure_matches_ts_oracle_cases() {
        let disconnected = WindowsSessionInfo {
            session_id: 2,
            state: WindowsConnectState::Disconnected,
            is_console: false,
        };
        let active = WindowsSessionInfo {
            session_id: 1,
            state: WindowsConnectState::Active,
            is_console: true,
        };
        let raw_no_stream = "[out#0/h264 @ 000001] Output file does not contain any stream";

        let msg_disc = explain_win32_capture_failure(raw_no_stream, Some(&disconnected));
        assert!(msg_disc.starts_with(SESSION_DISCONNECTED_MESSAGE));
        assert!(msg_disc.contains("Bring session back"));
        assert!(msg_disc.contains(raw_no_stream));
        assert!(explain_win32_capture_failure("boom", Some(&disconnected)).contains("disconnected"));

        for refused in [
            "Failed to capture image (error 5)",
            "Access is denied",
            raw_no_stream,
        ] {
            let msg = explain_win32_capture_failure(refused, None);
            assert!(msg.contains("Windows refused the screen capture"), "got: {msg}");
            assert!(msg.contains(refused));
        }
        assert!(
            explain_win32_capture_failure(raw_no_stream, Some(&active))
                .contains("Windows refused the screen capture")
        );

        let dxgi = explain_win32_capture_failure("Failed to enumerate DXGI output 0", None);
        assert!(dxgi.contains("Windows has no display to capture"));
        assert!(dxgi.contains("Failed to enumerate DXGI output 0"));

        assert_eq!(
            explain_win32_capture_failure("boom", Some(&active)),
            "Capture failed: boom"
        );
        // Word boundary prevents `myerror 5)` from matching `\berror 5\)`.
        assert_eq!(
            explain_win32_capture_failure("myerror 5)", None),
            "Capture failed: myerror 5)"
        );
    }
}
