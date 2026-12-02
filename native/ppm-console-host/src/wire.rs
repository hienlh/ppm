//! Messages between the service (session 0, owns the network) and its worker (SYSTEM, inside the
//! console session, owns capture and input). Two one-way pipes, one per direction, so a blocking
//! read never stalls a write on the same handle.
//!
//! Each message: `u32` little-endian length of what follows, one kind byte, then the payload.

use crate::displays::DisplayInfo;
use crate::input_approval::Approval;
use crate::protocol::{CaptureMethod, InputEvent};
use crate::surface::SurfaceKind;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};

pub const KIND_REPORT: u8 = 1;
/// One encoded picture, as [crate::video_feed::VideoUnit::to_wire] lays it out.
pub const KIND_FRAME: u8 = 2;
/// One Opus packet of the machine's sound (stereo, 48 kHz, 20 ms), as it is.
pub const KIND_AUDIO: u8 = 3;
pub const KIND_COMMAND: u8 = 10;
/// A 4K BGRA frame is ~33 MB raw but only encoded pictures cross; 16 MB is a generous ceiling.
pub const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// Worker to service.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "r", rename_all = "camelCase")]
pub enum WorkerReport {
    Surface {
        kind: SurfaceKind,
        desktop: Option<String>,
        detail: Option<String>,
        /// Which appearance of the surface (see `input_approval`); 0 when it has none.
        #[serde(default)]
        instance: u64,
    },
    Capture { method: CaptureMethod, width: u32, height: u32, error: Option<String> },
    Log { line: String },
    /// A bound input was dropped because the console no longer matched its approval. `target` is
    /// the elevated process it was aimed at, if that was the reason (0 otherwise).
    Refused {
        #[serde(default)]
        target: u64,
        /// Image name of that process (`taskmgr.exe`), shown to the owner before a fingerprint.
        #[serde(default)]
        image: String,
    },
    /// What is encoding the pictures now (`stats.encoder`).
    Encoder { name: String },
    /// The console's monitors (ordered as PPM's viewer orders them) and the one being captured.
    Displays { displays: Vec<DisplayInfo>, selected: Option<String> },
    /// Answer to `ClipboardGet`: the clipboard's text, or `None` when it holds none or could not be read.
    Clipboard { text: Option<String> },
    /// Whether privacy mode is up now; sent after every `Privacy` command, whatever came of it.
    Privacy { on: bool },
}

/// Service to worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "c", content = "v", rename_all = "camelCase")]
pub enum WorkerCommand {
    /// A signed-in viewer is (or is no longer) watching: capture only while true.
    Stream(bool),
    Capture(CaptureMethod),
    Input(InputEvent),
    /// A relay input: inject only if what the worker sees right before injecting still matches the
    /// approval it was decided under (`input_approval::allowed`).
    BoundInput { ev: InputEvent, approval: Approval },
    /// The next picture must decode on its own.
    Keyframe,
    /// Send JPEG only, never opening an H.264 encoder (`codec: "jpeg"` in config.json).
    JpegOnly,
    /// Capture the display with this id (`\\.\DISPLAY2`); an id no longer there means the primary.
    Display(String),
    /// Bitrate ratio (times the base bitrate of the capture size) and frame rate, from `quality`.
    Quality { ratio: f64, fps: u32 },
    /// Draw the mouse pointer into the pictures (on until told otherwise).
    Cursor(bool),
    /// Put this text on the console's clipboard (the normal desktop only, checked again by the worker).
    ClipboardSet { text: String },
    /// Read the clipboard's text; answered by `WorkerReport::Clipboard`.
    ClipboardGet,
    /// Black screen and blocked mouse and keyboard at the machine (security design D16), or back to normal.
    Privacy(bool),
    /// Capture the machine's sound and send it as `KIND_AUDIO` packets, or stop (security design D14).
    Audio(bool),
    /// Lock the console (the normal desktop only, checked again by the worker).
    Lock,
}

impl<'de> Deserialize<'de> for SurfaceKind {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Ok(match s.as_str() {
            "login" => SurfaceKind::Login,
            "lock" => SurfaceKind::Lock,
            "uac" => SurfaceKind::Uac,
            "secure" => SurfaceKind::Secure,
            "elevated" => SurfaceKind::Elevated,
            "none" => SurfaceKind::None,
            _ => SurfaceKind::Unknown,
        })
    }
}

pub fn write_message(w: &mut impl Write, kind: u8, payload: &[u8]) -> std::io::Result<()> {
    if payload.len() + 1 > MAX_MESSAGE_BYTES {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "message too large"));
    }
    let mut buf = Vec::with_capacity(5 + payload.len());
    buf.extend_from_slice(&((payload.len() + 1) as u32).to_le_bytes());
    buf.push(kind);
    buf.extend_from_slice(payload);
    w.write_all(&buf)?;
    w.flush()
}

pub fn read_message(r: &mut impl Read) -> std::io::Result<(u8, Vec<u8>)> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len == 0 || len > MAX_MESSAGE_BYTES {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("bad message length {len}")));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    let kind = body.remove(0);
    Ok((kind, body))
}

pub fn write_json<T: Serialize>(w: &mut impl Write, kind: u8, value: &T) -> std::io::Result<()> {
    let json = serde_json::to_vec(value).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    write_message(w, kind, &json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Button;

    #[test]
    fn round_trips_reports_frames_and_commands() {
        let mut buf = Vec::new();
        let report = WorkerReport::Surface { kind: SurfaceKind::Uac, desktop: Some("Winlogon".into()), detail: None, instance: 7 };
        write_json(&mut buf, KIND_REPORT, &report).unwrap();
        write_message(&mut buf, KIND_FRAME, &[0xFF, 0xD8, 0xFF]).unwrap();
        let cmd = WorkerCommand::Input(InputEvent::Pointer { x: 0.25, y: 0.5, button: Some(Button::Left), down: Some(true) });
        write_json(&mut buf, KIND_COMMAND, &cmd).unwrap();
        write_json(&mut buf, KIND_COMMAND, &WorkerCommand::Stream(true)).unwrap();

        let mut r = &buf[..];
        let (k, p) = read_message(&mut r).unwrap();
        assert_eq!((k, serde_json::from_slice::<WorkerReport>(&p).unwrap()), (KIND_REPORT, report));
        assert_eq!(read_message(&mut r).unwrap(), (KIND_FRAME, vec![0xFF, 0xD8, 0xFF]));
        let (_, p) = read_message(&mut r).unwrap();
        assert_eq!(serde_json::from_slice::<WorkerCommand>(&p).unwrap(), cmd);
        let (_, p) = read_message(&mut r).unwrap();
        assert_eq!(serde_json::from_slice::<WorkerCommand>(&p).unwrap(), WorkerCommand::Stream(true));
        assert!(read_message(&mut r).is_err());
    }

    #[test]
    fn refuses_absurd_lengths() {
        let mut r: &[u8] = &[0, 0, 0, 0];
        assert!(read_message(&mut r).is_err());
        let mut r: &[u8] = &[0xFF, 0xFF, 0xFF, 0x7F, 1];
        assert!(read_message(&mut r).is_err());
    }
}
