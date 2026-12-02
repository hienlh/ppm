//! The worker's hub as the session loop's [`Screen`]: the latest surface, the queue of encoded
//! pictures, and the way back to the console for input, Ctrl+Alt+Del and encoder settings.

use super::hub::Hub;
use super::sas;
use crate::input_approval::Approval;
use crate::protocol::{InputEvent, ServerMsg};
use crate::session_loop::{Screen, ScreenView};
use crate::video_feed::Pending;
use crate::wire::WorkerCommand;

impl Screen for Hub {
    fn view(&self) -> ScreenView {
        let snap = self.snapshot();
        let (width, height) = match &snap.capture {
            Some(ServerMsg::Capture { width, height, .. }) => (*width, *height),
            _ => (0, 0),
        };
        let privacy = self.privacy_state();
        ScreenView {
            privacy: privacy.0,
            privacy_version: privacy.1,
            surface: snap.surface,
            desktop: snap.desktop,
            surface_version: snap.surface_version,
            video_seq: snap.video_seq,
            encoder: snap.encoder,
            display: snap.display_selected.as_deref().and_then(|id| snap.displays.iter().position(|d| d.id == id)).unwrap_or(0),
            displays: snap.displays,
            width,
            height,
            instance: snap.surface_instance,
            refused: snap.refused,
            refused_target: snap.refused_target,
            refused_image: snap.refused_image,
        }
    }

    fn video_since(&self, seen: u64) -> Pending {
        Hub::video_since(self, seen)
    }

    fn keyframe(&self) {
        self.send(&WorkerCommand::Keyframe);
    }

    fn quality(&self, ratio: f64, fps: u32) {
        self.send(&WorkerCommand::Quality { ratio, fps });
    }

    /// The worker sends H.264 and falls back to JPEG if the machine's encoder fails (the video
    /// header says which, picture by picture), or JPEG only when config.json says so.
    fn codecs(&self) -> Vec<&'static str> {
        if self.jpeg_only() {
            vec!["jpeg"]
        } else {
            vec!["h264", "jpeg"]
        }
    }

    fn select_display(&self, id: &str) -> bool {
        if !self.snapshot().displays.iter().any(|d| d.id == id) {
            return false;
        }
        self.send(&WorkerCommand::Display(id.to_string()));
        true
    }

    /// The worker draws the pointer into each picture itself.
    fn draws_cursor(&self) -> bool {
        true
    }

    fn cursor(&self, on: bool) {
        self.send(&WorkerCommand::Cursor(on));
    }

    fn has_audio(&self) -> bool {
        true
    }

    fn audio(&self, on: bool) {
        self.send(&WorkerCommand::Audio(on));
    }

    fn audio_last(&self) -> u64 {
        Hub::audio_last(self)
    }

    fn audio_since(&self, seen: u64) -> Vec<(u64, Vec<u8>)> {
        Hub::audio_since(self, seen)
    }

    fn privacy(&self, on: bool) {
        self.send(&WorkerCommand::Privacy(on));
    }

    fn clipboard_set(&self, text: &str) {
        self.send(&WorkerCommand::ClipboardSet { text: text.to_string() });
    }

    fn clipboard_pull(&self) {
        self.take_clipboard_reply();
        self.send(&WorkerCommand::ClipboardGet);
    }

    fn clipboard_reply(&self) -> Option<Option<String>> {
        self.take_clipboard_reply()
    }

    fn input(&self, ev: InputEvent, approval: Option<Approval>) {
        self.send(&match approval {
            Some(approval) => WorkerCommand::BoundInput { ev, approval },
            None => WorkerCommand::Input(ev),
        });
    }

    fn sas(&self) -> Result<(), String> {
        sas::send_ctrl_alt_del()
    }

    fn streaming(&self, on: bool) {
        self.send(&WorkerCommand::Stream(on));
    }

    /// The worker locks the console from inside the console session (`desktop::lock_workstation`).
    fn can_lock_console(&self) -> bool {
        true
    }

    fn lock_console(&self) {
        self.send(&WorkerCommand::Lock);
    }
}
