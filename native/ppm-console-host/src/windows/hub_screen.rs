//! The worker's hub as the session loop's [`Screen`]: the latest surface and picture, and the way
//! back to the console for input and Ctrl+Alt+Del.

use super::hub::Hub;
use super::sas;
use crate::input_approval::Approval;
use crate::protocol::{InputEvent, ServerMsg};
use crate::session_loop::{Screen, ScreenView};
use crate::wire::WorkerCommand;

impl Screen for Hub {
    fn view(&self) -> ScreenView {
        let snap = self.snapshot();
        let (width, height) = match &snap.capture {
            Some(ServerMsg::Capture { width, height, .. }) => (*width, *height),
            _ => (0, 0),
        };
        ScreenView {
            surface: snap.surface,
            desktop: snap.desktop,
            surface_version: snap.surface_version,
            frame: snap.frame,
            frame_seq: snap.frame_seq,
            width,
            height,
            instance: snap.surface_instance,
            refused: snap.refused,
            refused_target: snap.refused_target,
            refused_image: snap.refused_image,
        }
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
}
