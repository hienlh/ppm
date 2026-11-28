//! Named pipes, all created with an explicit security descriptor and local clients only.
//!
//! - The control pipe takes exactly `off` from any signed-in user (turning the spike off is easy,
//!   turning it on needs an admin). Nothing else is read from it.
//! - The two worker pipes are SYSTEM-only, single-instance, and named with a random nonce.

use crate::lifecycle::{StopReason, StopSignal};
use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::io::FromRawHandle;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{LocalFree, ERROR_PIPE_CONNECTED, HLOCAL};
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND, PIPE_ACCESS_OUTBOUND,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, NAMED_PIPE_MODE, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};

/// SYSTEM only.
pub const SDDL_SYSTEM_ONLY: &str = "D:P(A;;GA;;;SY)";
/// SYSTEM and Administrators full; any interactive or authenticated user may write (to send `off`).
pub const SDDL_CONTROL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GW;;;IU)(A;;GW;;;AU)";

const BUFFER: u32 = 1024 * 1024;
const MAX_CONTROL_READERS: usize = 8;

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Which way bytes flow, seen from the server.
#[derive(Clone, Copy)]
pub enum Direction {
    /// The server reads, the client writes.
    Inbound,
    /// The server writes, the client reads.
    Outbound,
}

/// Create one instance of a byte-mode pipe protected by `sddl`. Does not wait for a client.
pub fn create_server(name: &str, sddl: &str, dir: Direction, first_instance: bool, max_instances: u32) -> std::io::Result<File> {
    let wide_sddl = wide_null(sddl);
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(wide_sddl.as_ptr()), SDDL_REVISION_1, &mut sd, None)
            .map_err(|e| std::io::Error::other(format!("SDDL: {e}")))?;
    }
    let attrs = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    };
    let access = match dir {
        Direction::Inbound => PIPE_ACCESS_INBOUND,
        Direction::Outbound => PIPE_ACCESS_OUTBOUND,
    };
    let open_mode = FILE_FLAGS_AND_ATTRIBUTES(access.0 | if first_instance { FILE_FLAG_FIRST_PIPE_INSTANCE.0 } else { 0 });
    let pipe_mode = NAMED_PIPE_MODE(PIPE_TYPE_BYTE.0 | PIPE_READMODE_BYTE.0 | PIPE_WAIT.0 | PIPE_REJECT_REMOTE_CLIENTS.0);
    let wide_name = wide_null(name);
    let handle = unsafe {
        CreateNamedPipeW(PCWSTR(wide_name.as_ptr()), open_mode, pipe_mode, max_instances, BUFFER, BUFFER, 0, Some(&attrs))
    };
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
    if handle.is_invalid() {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_handle(handle.0) })
}

/// Block until a client opens the pipe.
pub fn wait_for_client(pipe: &File) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    let handle = windows::Win32::Foundation::HANDLE(pipe.as_raw_handle());
    match unsafe { ConnectNamedPipe(handle, None) } {
        Ok(()) => Ok(()),
        Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => Ok(()),
        Err(e) => Err(std::io::Error::other(format!("ConnectNamedPipe: {e}"))),
    }
}

/// Open an existing pipe as a client.
pub fn open_client(name: &str, dir: Direction) -> std::io::Result<File> {
    let mut opts = std::fs::OpenOptions::new();
    match dir {
        // The server reads, so the client writes.
        Direction::Inbound => opts.write(true),
        Direction::Outbound => opts.read(true),
    };
    opts.open(name)
}

/// Serve the control pipe until the process ends: each connection may send `off` (up to 16 bytes
/// are read, surrounding whitespace ignored); anything else is ignored.
pub fn serve_control(name: &str, sddl: &str, signal: StopSignal, log: impl Fn(&str) + Send + Sync + 'static) -> std::io::Result<()> {
    let log = Arc::new(log);
    let readers = Arc::new(AtomicUsize::new(0));
    let mut first = true;
    loop {
        let pipe = create_server(name, sddl, Direction::Inbound, first, PIPE_UNLIMITED_INSTANCES)?;
        first = false;
        if wait_for_client(&pipe).is_err() {
            continue;
        }
        if readers.fetch_add(1, Ordering::SeqCst) >= MAX_CONTROL_READERS {
            readers.fetch_sub(1, Ordering::SeqCst);
            continue;
        }
        let (signal, log, readers) = (signal.clone(), log.clone(), readers.clone());
        std::thread::spawn(move || {
            let mut pipe = pipe;
            let mut buf = [0u8; 16];
            let n = pipe.read(&mut buf).unwrap_or(0);
            if std::str::from_utf8(&buf[..n]).map(str::trim) == Ok("off") {
                log("control pipe: off");
                signal.request(StopReason::OffCommand);
            } else {
                log("control pipe: ignored a message that was not `off`");
            }
            readers.fetch_sub(1, Ordering::SeqCst);
        });
    }
}

/// Client side of `off`, used by `ppm-console-host-spike.exe off`.
pub fn send_off(name: &str) -> std::io::Result<()> {
    let mut pipe = open_client(name, Direction::Inbound)?;
    pipe.write_all(b"off")?;
    pipe.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn unique(name: &str) -> String {
        let mut nonce = [0u8; 8];
        getrandom::getrandom(&mut nonce).unwrap();
        let hex: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
        format!(r"\\.\pipe\ppm-console-host-test-{name}-{hex}")
    }

    /// Everyone may use the test pipes: the tests run as a normal user, not SYSTEM.
    const SDDL_TEST: &str = "D:P(A;;GA;;;WD)";

    #[test]
    fn off_on_the_control_pipe_stops_the_run_and_other_text_does_not() {
        let name = unique("control");
        let signal = StopSignal::new();
        let (n, s) = (name.clone(), signal.clone());
        std::thread::spawn(move || serve_control(&n, SDDL_TEST, s, |_| {}));
        std::thread::sleep(Duration::from_millis(200));

        let mut junk = open_client(&name, Direction::Inbound).unwrap();
        junk.write_all(b"start").unwrap();
        drop(junk);
        std::thread::sleep(Duration::from_millis(200));
        assert!(!signal.is_stopped());

        send_off(&name).unwrap();
        assert!(signal.wait(Duration::from_secs(3)));
        assert_eq!(signal.reason(), Some(StopReason::OffCommand));
    }

    #[test]
    fn a_second_server_cannot_squat_a_first_instance_pipe() {
        let name = unique("squat");
        let _first = create_server(&name, SDDL_TEST, Direction::Inbound, true, 1).unwrap();
        assert!(create_server(&name, SDDL_TEST, Direction::Inbound, true, 1).is_err());
    }

    #[test]
    fn one_way_pipes_carry_bytes_both_ways() {
        let up = unique("up");
        let server = create_server(&up, SDDL_TEST, Direction::Inbound, true, 1).unwrap();
        let up2 = up.clone();
        let client = std::thread::spawn(move || {
            let mut c = open_client(&up2, Direction::Inbound).unwrap();
            c.write_all(b"frame").unwrap();
        });
        wait_for_client(&server).unwrap();
        let mut server = server;
        let mut got = [0u8; 5];
        server.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"frame");
        client.join().unwrap();
    }
}
