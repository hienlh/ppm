//! The console session's clipboard, text only (`CF_UNICODETEXT`). The worker runs on `winsta0` of
//! the console session, so it reads and writes the same clipboard as the signed-in user; whether
//! it may at all (the normal desktop only, never sign-in, lock or UAC) is decided by its caller.

use crate::viewer_messages::MAX_CLIPBOARD_BYTES;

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
/// protocol's limit in either direction.
pub fn get_text() -> Result<Option<String>, String> {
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

/// Replaces the clipboard with `text`.
pub fn set_text(text: &str) -> Result<(), String> {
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
