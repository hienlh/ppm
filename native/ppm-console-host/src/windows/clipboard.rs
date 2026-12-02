//! The console session's clipboard, text only (`CF_UNICODETEXT`). The worker runs on `winsta0` of
//! the console session, so it reads and writes the same clipboard as the signed-in user; whether
//! it may at all (the normal desktop only, never sign-in, lock or UAC) is decided by its caller.

use crate::viewer_messages::MAX_CLIPBOARD_BYTES;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

/// A clipboard call can wait on another program: reading text another program renders on demand
/// waits for it to answer, and emptying the clipboard tells its previous owner. A program that never
/// answers must not stall the worker (and with it the picture, input and privacy mode), so each call
/// runs on a thread of its own and is given up after this long.
const CALL_TIMEOUT: Duration = Duration::from_secs(2);
/// Clipboard text over this size is refused before it is copied out of the clipboard's memory.
const MAX_BLOCK_BYTES: usize = 2 * 1024 * 1024;
/// Set while a clipboard call is running (including one that was given up and is still stuck).
static BUSY: AtomicBool = AtomicBool::new(false);

/// Runs `f` on its own thread, at most one at a time, waiting `CALL_TIMEOUT` for it.
fn timed<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    if BUSY.swap(true, Ordering::SeqCst) {
        return Err("an earlier clipboard call has not finished".into());
    }
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let r = f();
        BUSY.store(false, Ordering::SeqCst);
        let _ = tx.send(r);
    });
    rx.recv_timeout(CALL_TIMEOUT).unwrap_or_else(|_| Err("the clipboard did not answer in time".into()))
}

#[link(name = "user32")]
#[allow(non_snake_case)]
extern "system" {
    fn OpenClipboard(hWndNewOwner: isize) -> i32;
    fn CloseClipboard() -> i32;
    fn EmptyClipboard() -> i32;
    fn SetClipboardData(uFormat: u32, hMem: isize) -> isize;
    fn GetClipboardData(uFormat: u32) -> isize;
    fn IsClipboardFormatAvailable(format: u32) -> i32;
}

#[link(name = "kernel32")]
#[allow(non_snake_case)]
extern "system" {
    fn GlobalAlloc(uFlags: u32, dwBytes: usize) -> isize;
    fn GlobalLock(hMem: isize) -> *mut u8;
    fn GlobalUnlock(hMem: isize) -> i32;
    fn GlobalFree(hMem: isize) -> isize;
    fn GlobalSize(hMem: isize) -> usize;
}

const CF_UNICODETEXT: u32 = 13;
const GMEM_MOVEABLE: u32 = 0x0002;

/// Another program can hold the clipboard for a moment; try a few times before giving up.
fn open() -> Result<Clipboard, String> {
    for _ in 0..10 {
        if unsafe { OpenClipboard(0) } != 0 {
            return Ok(Clipboard);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    Err(format!("the clipboard is busy: {}", std::io::Error::last_os_error()))
}

/// Closes the clipboard however the caller leaves.
struct Clipboard;

impl Drop for Clipboard {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}

/// The clipboard's text; `Ok(None)` when it holds no text. Refused over 1 MB (as UTF-8), the
/// protocol's limit in either direction, and when the clipboard does not answer in time.
pub fn get_text() -> Result<Option<String>, String> {
    timed(read_text)
}

fn read_text() -> Result<Option<String>, String> {
    let _open = open()?;
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 {
            return Ok(None);
        }
        let handle = GetClipboardData(CF_UNICODETEXT);
        if handle == 0 {
            return Err(format!("GetClipboardData: {}", std::io::Error::last_os_error()));
        }
        let size = GlobalSize(handle);
        if size > MAX_BLOCK_BYTES {
            return Err(format!("the clipboard text is too large ({size} bytes)"));
        }
        let ptr = GlobalLock(handle) as *const u16;
        if ptr.is_null() {
            return Err("the clipboard text could not be read".into());
        }
        // Up to the first NUL, never past the block (a program can put text with no terminator).
        let units = std::slice::from_raw_parts(ptr, size / 2);
        let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
        let text = String::from_utf16_lossy(&units[..end]);
        GlobalUnlock(handle);
        if text.len() > MAX_CLIPBOARD_BYTES {
            return Err(format!("the clipboard text is over 1 MB ({} bytes)", text.len()));
        }
        Ok(Some(text))
    }
}

/// Replaces the clipboard with `text`; refused when the clipboard does not answer in time.
pub fn set_text(text: &str) -> Result<(), String> {
    let text = text.to_string();
    timed(move || write_text(&text))
}

fn write_text(text: &str) -> Result<(), String> {
    let mut units: Vec<u16> = text.encode_utf16().collect();
    units.push(0);
    let _open = open()?;
    unsafe {
        if EmptyClipboard() == 0 {
            return Err(format!("EmptyClipboard: {}", std::io::Error::last_os_error()));
        }
        let bytes = units.len() * 2;
        let handle = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if handle == 0 {
            return Err("out of memory for the clipboard text".into());
        }
        let ptr = GlobalLock(handle);
        if ptr.is_null() {
            GlobalFree(handle);
            return Err("the clipboard block could not be locked".into());
        }
        std::ptr::copy_nonoverlapping(units.as_ptr() as *const u8, ptr, bytes);
        GlobalUnlock(handle);
        // Once SetClipboardData succeeds the system owns the block; until then it is ours to free.
        if SetClipboardData(CF_UNICODETEXT, handle) == 0 {
            let err = std::io::Error::last_os_error();
            GlobalFree(handle);
            return Err(format!("SetClipboardData: {err}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A call that never answers is given up on, the next one is refused while it is still stuck,
    /// and calls work again once it ends. The real clipboard is never touched here.
    #[test]
    fn a_stuck_clipboard_call_is_given_up_and_not_piled_onto() {
        let started = std::time::Instant::now();
        let stuck = timed(|| {
            std::thread::sleep(CALL_TIMEOUT + Duration::from_millis(800));
            Ok(1)
        });
        assert!(stuck.unwrap_err().contains("in time"));
        assert!(started.elapsed() < CALL_TIMEOUT + Duration::from_millis(500), "the caller did not wait for it");
        assert!(timed(|| Ok(2)).unwrap_err().contains("not finished"), "no second call on top of a stuck one");
        std::thread::sleep(Duration::from_millis(1_200));
        assert_eq!(timed(|| Ok(3)), Ok(3));
    }
}