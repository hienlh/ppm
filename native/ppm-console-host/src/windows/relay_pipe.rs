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
use crate::sealed_frame::{plain_frame, MAX_PRE_AUTH_FRAME, MAX_VIEWER_FRAME};
use crate::service_messages::{ByeReason, ServiceMsg};
use crate::session_loop::{self, Screen};
use std::fs::File;
use std::io::Read;
use std::os::windows::io::AsRawHandle;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{GetLengthSid, GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
use windows::Win32::Security::RevertToSelf;
use windows::Win32::System::Pipes::{ImpersonateNamedPipeClient, PeekNamedPipe};
use windows::Win32::System::RemoteDesktop::WTSQueryUserToken;
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread, OpenProcessToken, OpenThreadToken};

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
    /// A record already read (the first one, read so the client could be impersonated) and not yet
    /// handed to the handshake.
    held: Option<Vec<u8>>,
    /// Largest record accepted: refused from its header, before its body is read.
    limit: usize,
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

    fn set_limit(&mut self, bytes: usize) {
        self.limit = bytes;
    }

    fn recv(&mut self, wait: Duration) -> std::io::Result<Option<Vec<u8>>> {
        if let Some(record) = self.held.take() {
            return Ok(Some(record));
        }
        let until = Instant::now() + wait;
        loop {
            let mut header = [0u8; 4];
            if self.available(Some(&mut header))? >= 4 {
                let len = u32::from_be_bytes(header) as usize;
                if len == 0 || len > self.limit.min(MAX_VIEWER_FRAME) {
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

/// Whether the client of `pipe` runs as the expected user. A PPM token of one Windows user must
/// never open another user's console.
///
/// Taken from the client's own token by impersonation, not by looking its process ID up: a process
/// ID can be reused between the lookup and the check. Windows allows impersonation only after the
/// server has read from the pipe, so the caller reads the first record first.
fn client_is_expected_user(pipe: &File, check: ClientCheck) -> Result<bool, String> {
    unsafe {
        ImpersonateNamedPipeClient(HANDLE(pipe.as_raw_handle())).map_err(|e| format!("impersonate the client: {e}"))?;
        let mut token = HANDLE::default();
        let opened = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut token);
        let _ = RevertToSelf();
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
            let mut link = PipeLink { pipe, held: None, limit: MAX_PRE_AUTH_FRAME };
            // The first record (the viewer's hello) has to be read before Windows lets the service
            // impersonate the client; it is kept and handed to the handshake untouched.
            match link.recv(Duration::from_secs(5)) {
                Ok(Some(first)) => link.held = Some(first),
                _ => return,
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relay_framing::read_record;
    use windows::Win32::Security::{GetTokenInformation as TokenInfo, TokenElevation, TOKEN_ELEVATION};

    fn unique(name: &str) -> String {
        let mut nonce = [0u8; 8];
        getrandom::getrandom(&mut nonce).unwrap();
        let hex: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
        format!(r"\\.\pipe\ppm-console-host-test-{name}-{hex}")
    }

    /// Whether this test runs with an elevated token (then Administrators applies and the "no new
    /// instance" check cannot be shown).
    fn elevated() -> bool {
        unsafe {
            let mut token = HANDLE::default();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
                return false;
            }
            let mut e = TOKEN_ELEVATION::default();
            let mut len = 0u32;
            let ok = TokenInfo(token, TokenElevation, Some((&mut e as *mut TOKEN_ELEVATION).cast()), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut len).is_ok();
            let _ = CloseHandle(token);
            ok && e.TokenIsElevated != 0
        }
    }

    fn open_client(name: &str) -> std::io::Result<File> {
        std::fs::OpenOptions::new().read(true).write(true).open(name)
    }

    #[test]
    fn the_installed_dacl_lets_a_signed_in_user_connect_but_never_add_an_instance() {
        let name = unique("installed");
        let _server = create_server_sized(&name, SDDL_RELAY, Direction::Duplex, true, MAX_INSTANCES, PIPE_BUFFER).expect("first instance");
        // The lesson of the control pipe: a DACL that looks right can still refuse the open.
        open_client(&name).expect("a signed-in user opens the relay pipe for read and write");
        if elevated() {
            println!("running elevated: Administrators applies, the instance check is not meaningful here");
            return;
        }
        let second = create_server_sized(&name, SDDL_RELAY, Direction::Duplex, false, MAX_INSTANCES, PIPE_BUFFER);
        let err = second.expect_err("a normal user must not add a server instance and pose as the service");
        assert_eq!(err.raw_os_error(), Some(5), "access denied, not some other failure: {err}");
    }

    #[test]
    fn the_developer_dacl_lets_its_owner_add_instances() {
        let name = unique("dev");
        let _first = create_server_sized(&name, SDDL_DEV_RELAY, Direction::Duplex, true, MAX_INSTANCES, PIPE_BUFFER).expect("first instance");
        let _second = create_server_sized(&name, SDDL_DEV_RELAY, Direction::Duplex, false, MAX_INSTANCES, PIPE_BUFFER).expect("the owner adds a waiting instance");
        assert!(create_server_sized(&name, SDDL_DEV_RELAY, Direction::Duplex, true, MAX_INSTANCES, PIPE_BUFFER).is_err(), "FIRST_PIPE_INSTANCE refuses a name already in use");
    }

    #[test]
    fn records_cross_both_ways_and_the_same_user_is_accepted() {
        let name = unique("roundtrip");
        let server = create_server_sized(&name, SDDL_DEV_RELAY, Direction::Duplex, true, MAX_INSTANCES, PIPE_BUFFER).unwrap();
        let mut client = open_client(&name).unwrap();
        wait_for_client(&server).unwrap();
        let mut link = PipeLink { pipe: server, held: None, limit: MAX_VIEWER_FRAME };
        assert!(client_is_expected_user(&link.pipe, ClientCheck::SameUserAsService).is_err(), "no impersonation before the first read");
        assert_eq!(link.recv(Duration::from_millis(50)).unwrap(), None, "nothing sent yet");
        write_record(&mut client, b"\x01{\"t\":\"hello\"}").unwrap();
        let first = link.recv(Duration::from_secs(2)).unwrap();
        assert_eq!(first.as_deref(), Some(&b"\x01{\"t\":\"hello\"}"[..]));
        assert_eq!(client_is_expected_user(&link.pipe, ClientCheck::SameUserAsService), Ok(true), "the client's own token, by impersonation");
        // Without SYSTEM, Windows will not say who is at the console: the installed check fails closed.
        assert!(client_is_expected_user(&link.pipe, ClientCheck::ConsoleUser).is_err());
        link.held = first;
        assert_eq!(link.recv(Duration::from_millis(10)).unwrap().as_deref(), Some(&b"\x01{\"t\":\"hello\"}"[..]), "the held hello reaches the handshake");
        link.send(b"\x10reply").unwrap();
        assert_eq!(read_record(&mut client, 1024).unwrap(), b"\x10reply");
        write_record(&mut client, &vec![0x10; 1024 * 1024]).unwrap();
        assert_eq!(link.recv(Duration::from_secs(5)).unwrap().map(|r| r.len()), Some(1024 * 1024), "a 1 MB clipboard frame arrives whole");
        link.set_limit(MAX_PRE_AUTH_FRAME);
        write_record(&mut client, &vec![0x10; MAX_PRE_AUTH_FRAME + 1]).unwrap();
        assert!(link.recv(Duration::from_secs(2)).is_err(), "before sign-in a big record is refused from its header");
    }
}