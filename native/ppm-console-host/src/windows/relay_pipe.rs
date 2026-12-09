//! The relay's door: PPM's server connects to this pipe and copies each viewer WebSocket message
//! into one record (`relay_framing`). The service keeps one instance waiting at all times, so a
//! client never sits in `WaitNamedPipe`, and accepts a client only when the process at the other end
//! runs as the user signed in at the console.

use super::pipes::{create_server_sized, wait_for_client, Direction};
use super::console_reclaim::{bring_session_to_console, user_sessions};
use super::session::{console_session, token_user, user_signed_in};
use crate::frame_link::FrameLink;
use crate::gatekeeper::{Clock, Gatekeeper};
use crate::handshake::Path;
use crate::handshake_server::seal_json;
use crate::reclaim::{offer_for, take_reclaim, watch_until_unwatched, ReclaimHost, ReclaimLimiter};
use crate::relay_framing::write_record;
use crate::sealed_frame::{parse_plain_frame, plain_frame, MAX_PRE_AUTH_FRAME, MAX_VIEWER_FRAME};
use crate::service_messages::{ByeReason, ServiceMsg};
use crate::session_loop::{self, Screen};
use crate::viewer_messages::{parse_viewer, ViewerMsg};
use std::fs::File;
use std::io::Read;
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::TOKEN_QUERY;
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

/// Whether a client running as `client` may use the relay, given who is signed in at the console
/// (`None`: nobody). Nobody there is `no-console-user`, someone else is `wrong-user`: the viewer
/// says "close Remote Desktop or sign in at the machine" for the first, "a different user" for the
/// second.
pub fn relay_client_verdict(console_user: Option<&[u8]>, client: Option<&[u8]>) -> Result<(), ByeReason> {
    match (console_user, client) {
        (None, _) => Err(ByeReason::NoConsoleUser),
        (Some(expected), Some(c)) if c == expected => Ok(()),
        _ => Err(ByeReason::WrongUser),
    }
}

/// The SID bytes of the user the client of `pipe` runs as (`None`: a token with no user).
///
/// Taken from the client's own token by impersonation, not by looking its process ID up: a process
/// ID can be reused between the lookup and the check. Windows allows impersonation only after the
/// server has read from the pipe, so the caller reads the first record first.
fn client_user(pipe: &File) -> Result<Option<Vec<u8>>, String> {
    unsafe {
        ImpersonateNamedPipeClient(HANDLE(pipe.as_raw_handle())).map_err(|e| format!("impersonate the client: {e}"))?;
        let mut token = HANDLE::default();
        let opened = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut token);
        let _ = RevertToSelf();
        opened.map_err(|e| format!("client token: {e}"))?;
        let client = token_user(token);
        let _ = CloseHandle(token);
        Ok(client)
    }
}

/// Whether a client running as `client` is the expected user: `Ok(Ok(()))` admits it,
/// `Ok(Err(reason))` refuses it with that reason. A PPM token of one Windows user must never open
/// another user's console.
fn client_is_expected_user(client: Option<&[u8]>, check: ClientCheck) -> Result<Result<(), ByeReason>, String> {
    unsafe {
        let mut expected_token = HANDLE::default();
        match check {
            ClientCheck::ConsoleUser => {
                // No console session (Windows switching) or one with nobody signed in (the sign-in
                // screen, a disconnected console, Remote Desktop holding the user's session).
                let Some(session) = console_session().filter(|s| user_signed_in(*s)) else {
                    return Ok(relay_client_verdict(None, client));
                };
                WTSQueryUserToken(session, &mut expected_token).map_err(|e| format!("console user token: {e}"))?;
            }
            ClientCheck::SameUserAsService => {
                OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut expected_token).map_err(|e| format!("own token: {e}"))?;
            }
        }
        let expected = token_user(expected_token);
        let _ = CloseHandle(expected_token);
        // A token with no user to read refuses, never admits.
        Ok(match expected {
            Some(e) => relay_client_verdict(Some(&e), client),
            None => Err(ByeReason::WrongUser),
        })
    }
}

/// Whether the viewer's `hello` (the record held before the handshake) announces a reclaim.
fn hello_asks_reclaim(first: Option<&[u8]>) -> bool {
    let Some(frame) = first else { return false };
    matches!(parse_plain_frame(frame).and_then(|json| parse_viewer(json.as_bytes())), Ok(ViewerMsg::Hello { reclaim: true, .. }))
}

/// Bringing back one session, for one relay client: the installed service only.
struct ConsoleReclaim {
    /// The session the client could bring back before it signed in; `None` when the client's user
    /// was already at the console then (there is nothing to move).
    session: Option<u32>,
    client: Option<Vec<u8>>,
}

impl ConsoleReclaim {
    /// The console, when moving the session there is still right: nobody signed in at the console
    /// now, and the session chosen before the sign-in (which can take two minutes) is still this
    /// client's user's one session to bring back, not a reused id or someone who came along.
    fn console_if_ready(&self) -> Result<u32, String> {
        let session = self.session.ok_or("no session of this user to bring back")?;
        let console = console_session().ok_or("Windows is switching the console session")?;
        if user_signed_in(console) {
            return Err("someone signed in at the machine meanwhile".into());
        }
        if offer_for(&user_sessions(), self.client.as_deref()).1 != Some(session) {
            return Err(format!("session {session} is no longer this user's to bring back"));
        }
        Ok(console)
    }
}

impl ReclaimHost for ConsoleReclaim {
    fn client_at_console(&self) -> bool {
        matches!(client_is_expected_user(self.client.as_deref(), ClientCheck::ConsoleUser), Ok(Ok(())))
    }

    fn ready(&self) -> Result<(), String> {
        self.console_if_ready().map(|_| ())
    }

    fn bring_back(&self) -> Result<(), String> {
        // Checked again right before the call, not only before the rate limit.
        let console = self.console_if_ready()?;
        bring_session_to_console(self.session.expect("checked"), console)
    }
}

/// Whether a watch is already waiting to lock the console a reclaim unlocked: one at a time.
static LOCK_WATCH: AtomicBool = AtomicBool::new(false);

/// After a reclaim unlocked the console: lock it again once no viewer has been connected for
/// `reclaim::LOCK_AFTER_UNWATCHED` (the tab closed, or the network dropped and the session was not
/// resumed), or when the service stops. The second lock exception of security design D8 (card
/// 632ddb62, 09/12): only ever started here, after a reclaim.
fn start_lock_watch(gate: Arc<Gatekeeper>, screen: Arc<dyn Screen + Send + Sync>, clock: Arc<Clock>, stopping: Arc<dyn Fn() -> bool + Send + Sync>, log: Arc<dyn Fn(&str) + Send + Sync>) {
    if LOCK_WATCH.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(move || {
        watch_until_unwatched(&|| gate.viewer_connected(), &|| screen.lock_console(), &*clock, &*stopping, &*log, Duration::from_secs(1));
        LOCK_WATCH.store(false, Ordering::SeqCst);
    });
}

/// How often the relay brings a session back, for the life of the service.
static RECLAIMS: Mutex<ReclaimLimiter> = Mutex::new(ReclaimLimiter::new());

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
            let client = match client_user(&link.pipe) {
                Ok(c) => c,
                Err(e) => {
                    log(&format!("relay: could not check the client: {e}"));
                    let _ = link.send(&plain_frame(&ServiceMsg::Bye { reason: ByeReason::WrongUser }.to_json()).expect("fits"));
                    return;
                }
            };
            let asks_reclaim = hello_asks_reclaim(link.held.as_deref());
            if asks_reclaim && !matches!(check, ClientCheck::ConsoleUser) {
                // The developer mode never moves sessions: it cannot, and must not count the limit.
                log("relay: refused a reclaim in developer mode");
                let _ = link.send(&plain_frame(&ServiceMsg::Bye { reason: ByeReason::Protocol }.to_json()).expect("fits"));
                return;
            }
            // The session to bring back when nobody is at the console; none when someone is.
            let mut reclaim_target = None;
            match client_is_expected_user(client.as_deref(), check) {
                Ok(Ok(())) => {}
                Ok(Err(ByeReason::NoConsoleUser)) if matches!(check, ClientCheck::ConsoleUser) => {
                    // Before any sign-in the client only learns about its own user's session.
                    let (offer, target) = offer_for(&user_sessions(), client.as_deref());
                    match target.filter(|_| asks_reclaim) {
                        Some(t) => reclaim_target = Some(t),
                        None => {
                            log(&format!("relay: refused a client: nobody is signed in at the console (its user's session: {offer:?})"));
                            let _ = link.send(&plain_frame(&ServiceMsg::no_console_user(offer).to_json()).expect("fits"));
                            return;
                        }
                    }
                }
                Ok(Err(reason)) => {
                    log(if reason == ByeReason::NoConsoleUser {
                        "relay: refused a client: nobody is signed in at the console"
                    } else {
                        "relay: refused a client that is not the console user"
                    });
                    let _ = link.send(&plain_frame(&ServiceMsg::Bye { reason }.to_json()).expect("fits"));
                    return;
                }
                Err(e) => {
                    log(&format!("relay: could not check the client: {e}"));
                    let _ = link.send(&plain_frame(&ServiceMsg::Bye { reason: ByeReason::WrongUser }.to_json()).expect("fits"));
                    return;
                }
            }
            let Some(mut grant) = gate.admit(&mut link, Path::Relay, None, &*clock, &*log) else { return };
            if asks_reclaim {
                // A viewer that announced a reclaim sends it first, whether or not anything is left
                // to bring back by now (someone may have signed in at the machine meanwhile).
                let host = ConsoleReclaim { session: reclaim_target, client: client.clone() };
                let Some(g) = take_reclaim(&mut link, grant, &gate, &*clock, &*log, &RECLAIMS, &host) else { return };
                grant = g;
                if reclaim_target.is_some() {
                    start_lock_watch(gate.clone(), screen.clone(), clock.clone(), stopping.clone(), log.clone());
                }
                // Whoever is at the console now must still be this client's user.
                if !host.client_at_console() {
                    log("relay: refused a client that is not the console user");
                    let _ = link.send(&seal_json(&mut grant.sealer, &ServiceMsg::Bye { reason: ByeReason::WrongUser }));
                    gate.connection_closed(&grant, clock());
                    return;
                }
            }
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

    /// Nobody at the console is told apart from someone else at the console: the viewer tells the
    /// user to close Remote Desktop or sign in for the first, "a different user" for the second.
    #[test]
    fn nobody_at_the_console_and_another_user_are_told_apart() {
        let (me, other) = (b"S-1-5-21-1".as_slice(), b"S-1-5-21-2".as_slice());
        assert_eq!(relay_client_verdict(None, Some(me)), Err(ByeReason::NoConsoleUser));
        assert_eq!(relay_client_verdict(None, None), Err(ByeReason::NoConsoleUser));
        assert_eq!(relay_client_verdict(Some(other), Some(me)), Err(ByeReason::WrongUser));
        assert_eq!(relay_client_verdict(Some(me), None), Err(ByeReason::WrongUser), "a client with no user never gets in");
        assert_eq!(relay_client_verdict(Some(me), Some(me)), Ok(()));
        assert_eq!(serde_json::to_value(ByeReason::NoConsoleUser).unwrap(), "no-console-user");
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
        assert!(client_user(&link.pipe).is_err(), "no impersonation before the first read");
        assert_eq!(link.recv(Duration::from_millis(50)).unwrap(), None, "nothing sent yet");
        write_record(&mut client, b"\x01{\"t\":\"hello\"}").unwrap();
        let first = link.recv(Duration::from_secs(2)).unwrap();
        assert_eq!(first.as_deref(), Some(&b"\x01{\"t\":\"hello\"}"[..]));
        let me = client_user(&link.pipe).expect("the client's own token, by impersonation");
        assert!(me.is_some());
        assert_eq!(client_is_expected_user(me.as_deref(), ClientCheck::SameUserAsService), Ok(Ok(())), "the client's own user");
        // Without SYSTEM, Windows will not say who is at the console (or, with nobody signed in there,
        // the answer is no-console-user): either way the installed check never admits from here.
        let installed = client_is_expected_user(me.as_deref(), ClientCheck::ConsoleUser);
        assert!(!matches!(installed, Ok(Ok(()))), "{installed:?}");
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