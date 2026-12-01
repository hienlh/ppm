//! The relay's door: PPM's server connects to this pipe and copies each viewer WebSocket message
//! into one record (`relay_framing`). The service keeps one instance waiting at all times, so a
//! client never sits in `WaitNamedPipe`, and accepts a client only when the process at the other end
//! runs as the user signed in at the console.

use super::pipes::{create_server_sized, wait_for_client, Direction};
use super::session::console_session;
use crate::frame_link::FrameLink;
use crate::gatekeeper::{Clock, Gatekeeper};
use crate::handshake::Path;
use crate::relay_framing::write_record;
use crate::sealed_frame::{plain_frame, MAX_VIEWER_FRAME};
use crate::service_messages::{ByeReason, ServiceMsg};
use crate::session_loop::{self, Screen};
use std::fs::File;
use std::io::Read;
use std::os::windows::io::AsRawHandle;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{GetLengthSid, GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
use windows::Win32::System::Pipes::{GetNamedPipeClientProcessId, PeekNamedPipe};
use windows::Win32::System::RemoteDesktop::WTSQueryUserToken;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};

pub const RELAY_PIPE: &str = r"\\.\pipe\ProtectedPrefix\Administrators\ppm-console-host-relay";
/// SYSTEM and Administrators full. Signed-in users get read and write (`0x12019B` = SYNCHRONIZE |
/// READ_CONTROL | FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_EA | FILE_WRITE_EA |
/// FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES), and never FILE_CREATE_PIPE_INSTANCE, so a user
/// process cannot add an instance of its own and pose as the service.
pub const SDDL_RELAY: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x12019B;;;IU)";
/// The developer mode runs as a normal user, who cannot create names under ProtectedPrefix and
/// needs instance-creation rights on its own pipe: the owner (the user who created it) gets all.
pub const SDDL_DEV_RELAY: &str = "D:P(A;;GA;;;OW)(A;;0x12019B;;;IU)";

/// Whom the relay accepts at the other end of the pipe.
#[derive(Clone, Copy)]
pub enum ClientCheck {
    /// The installed service: the user signed in at the console.
    ConsoleUser,
    /// The developer mode: the same user the binary runs as (it has no right to ask Windows who
    /// is at the console).
    SameUserAsService,
}
/// Enough for the handshake slots plus one open session and one spare waiting.
const MAX_INSTANCES: u32 = 6;
/// Holds the largest viewer frame whole, so a record is only read once all of it has arrived.
const PIPE_BUFFER: u32 = 2 * 1024 * 1024;

/// One relay connection as a [`FrameLink`]. Reads only ever take bytes `PeekNamedPipe` says are
/// there, so a half-sent record never blocks the writer thread on the same handle.
pub struct PipeLink {
    pipe: File,
}

impl PipeLink {
    fn available(&self, header: Option<&mut [u8; 4]>) -> std::io::Result<u32> {
        let handle = HANDLE(self.pipe.as_raw_handle());
        let mut avail = 0u32;
        let mut read = 0u32;
        let (buf, len) = match header {
            Some(h) => (Some(h.as_mut_ptr().cast()), 4),
            None => (None, 0),
        };
        unsafe { PeekNamedPipe(handle, buf, len, Some(&mut read), Some(&mut avail), None) }.map_err(|e| std::io::Error::new(std::io::ErrorKind::BrokenPipe, e.to_string()))?;
        Ok(avail)
    }
}

impl FrameLink for PipeLink {
    fn send(&mut self, frame: &[u8]) -> std::io::Result<()> {
        write_record(&mut self.pipe, frame)
    }

    fn recv(&mut self, wait: Duration) -> std::io::Result<Option<Vec<u8>>> {
        let until = Instant::now() + wait;
        loop {
            let mut header = [0u8; 4];
            if self.available(Some(&mut header))? >= 4 {
                let len = u32::from_be_bytes(header) as usize;
                if len == 0 || len > MAX_VIEWER_FRAME {
                    return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("relay record of {len} bytes")));
                }
                if self.available(None)? as usize >= 4 + len {
                    let mut record = vec![0u8; 4 + len];
                    self.pipe.read_exact(&mut record)?;
                    return Ok(Some(record.split_off(4)));
                }
            }
            if Instant::now() >= until {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// The SID bytes of a token's user.
unsafe fn token_user(token: HANDLE) -> Option<Vec<u8>> {
    let mut needed = 0u32;
    let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
    let mut buf = vec![0u8; needed as usize];
    GetTokenInformation(token, TokenUser, Some(buf.as_mut_ptr().cast()), needed, &mut needed).ok()?;
    let sid = (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid;
    let len = GetLengthSid(sid) as usize;
    Some(std::slice::from_raw_parts(sid.0 as *const u8, len).to_vec())
}

/// Whether the process at the other end of `pipe` runs as the expected user. A PPM token of one
/// Windows user must never open another user's console.
fn client_is_expected_user(pipe: &File, check: ClientCheck) -> Result<bool, String> {
    unsafe {
        let mut pid = 0u32;
        GetNamedPipeClientProcessId(HANDLE(pipe.as_raw_handle()), &mut pid).map_err(|e| format!("client pid: {e}"))?;
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).map_err(|e| format!("open client: {e}"))?;
        let mut token = HANDLE::default();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token);
        let _ = CloseHandle(process);
        opened.map_err(|e| format!("client token: {e}"))?;
        let client = token_user(token);
        let _ = CloseHandle(token);
        let mut expected_token = HANDLE::default();
        match check {
            ClientCheck::ConsoleUser => {
                let session = console_session().ok_or("no console session")?;
                WTSQueryUserToken(session, &mut expected_token).map_err(|e| format!("console user token: {e}"))?;
            }
            ClientCheck::SameUserAsService => {
                OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut expected_token).map_err(|e| format!("own token: {e}"))?;
            }
        }
        let expected = token_user(expected_token);
        let _ = CloseHandle(expected_token);
        Ok(client.is_some() && client == expected)
    }
}

/// Where and for whom the relay pipe is served.
#[derive(Clone)]
pub struct RelayPipeConfig {
    pub name: String,
    pub sddl: String,
    pub check: ClientCheck,
}

impl RelayPipeConfig {
    pub fn installed() -> Self {
        Self { name: RELAY_PIPE.into(), sddl: SDDL_RELAY.into(), check: ClientCheck::ConsoleUser }
    }
}

/// Serve the relay pipe until `stopping` turns true.
pub fn serve(cfg: RelayPipeConfig, gate: Arc<Gatekeeper>, screen: Arc<dyn Screen + Send + Sync>, clock: Arc<Clock>, stopping: Arc<dyn Fn() -> bool + Send + Sync>, log: Arc<dyn Fn(&str) + Send + Sync>) {
    let mut first = true;
    while !stopping() {
        let pipe = match create_server_sized(&cfg.name, &cfg.sddl, Direction::Duplex, first, MAX_INSTANCES, PIPE_BUFFER) {
            Ok(p) => p,
            Err(e) => {
                log(&format!("relay pipe: {e}"));
                if first {
                    // Someone else holds the name: never serve under it.
                    return;
                }
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
        };
        first = false;
        if wait_for_client(&pipe).is_err() {
            continue;
        }
        let (gate, screen, clock, stopping, log, check) = (gate.clone(), screen.clone(), clock.clone(), stopping.clone(), log.clone(), cfg.check);
        std::thread::spawn(move || {
            let mut link = PipeLink { pipe };
            match client_is_expected_user(&link.pipe, check) {
                Ok(true) => {}
                Ok(false) => {
                    log("relay: refused a client that is not the console user");
                    let _ = link.send(&plain_frame(&ServiceMsg::Bye { reason: ByeReason::WrongUser }.to_json()).expect("fits"));
                    return;
                }
                Err(e) => {
                    log(&format!("relay: could not check the client: {e}"));
                    let _ = link.send(&plain_frame(&ServiceMsg::Bye { reason: ByeReason::WrongUser }.to_json()).expect("fits"));
                    return;
                }
            }
            let Some(grant) = gate.admit(&mut link, Path::Relay, None, &*clock, &*log) else { return };
            let reason = session_loop::run(&mut link, grant, &gate, &*screen, &*clock, &*stopping, &*log);
            log(&format!("relay session ended: {reason:?}"));
        });
    }
}
