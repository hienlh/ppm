//! Privacy mode at the machine (security design D16): a black window over the whole normal desktop
//! that the capture leaves out, so the person at the machine sees black while the viewer still sees
//! the desktop, and the machine's own mouse and keyboard blocked while it is up.
//!
//! - The window lives on a thread of its own, attached to the `Default` desktop: a thread that owns
//!   a window can no longer switch desktops, and the worker's main thread follows the input desktop.
//! - It is click-through (`WS_EX_TRANSPARENT`, `HTTRANSPARENT`), never activated, and put back on top
//!   twice a second, so the viewer's clicks reach the windows under it.
//! - `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` keeps it out of the pictures. Without it the
//!   viewer would see black too, so a window that cannot be excluded is never shown.
//! - `BlockInput` must be called by the thread that injects the viewer's input (the worker's main
//!   thread): input that thread sends still goes through. Ctrl+Alt+Del at the machine always lifts
//!   it (Windows does that), and it ends with the worker process.
//! - Nothing here changes the display configuration or the registry.

use std::sync::mpsc;
use std::thread::JoinHandle;

#[link(name = "user32")]
#[allow(non_snake_case)]
extern "system" {
    fn OpenDesktopW(lpszDesktop: *const u16, dwFlags: u32, fInherit: i32, dwDesiredAccess: u32) -> isize;
    fn SetThreadDesktop(hDesktop: isize) -> i32;
    fn CloseDesktop(hDesktop: isize) -> i32;
    fn RegisterClassExW(lpwcx: *const WndClassExW) -> u16;
    fn CreateWindowExW(ex: u32, class: *const u16, name: *const u16, style: u32, x: i32, y: i32, w: i32, h: i32, parent: isize, menu: isize, instance: isize, param: *const u8) -> isize;
    fn DestroyWindow(hwnd: isize) -> i32;
    fn DefWindowProcW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn SetLayeredWindowAttributes(hwnd: isize, key: u32, alpha: u8, flags: u32) -> i32;
    fn SetWindowDisplayAffinity(hwnd: isize, affinity: u32) -> i32;
    fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
    fn SetWindowPos(hwnd: isize, after: isize, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
    fn SetTimer(hwnd: isize, id: usize, ms: u32, func: isize) -> usize;
    fn GetMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32) -> i32;
    fn TranslateMessage(msg: *const Msg) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn PostMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> i32;
    fn PostQuitMessage(code: i32);
    fn BlockInput(block: i32) -> i32;
}

#[link(name = "gdi32")]
#[allow(non_snake_case)]
extern "system" {
    fn GetStockObject(i: i32) -> isize;
}

#[link(name = "kernel32")]
#[allow(non_snake_case)]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> isize;
}

#[repr(C)]
struct WndClassExW {
    size: u32,
    style: u32,
    proc_: unsafe extern "system" fn(isize, u32, usize, isize) -> isize,
    cls_extra: i32,
    wnd_extra: i32,
    instance: isize,
    icon: isize,
    cursor: isize,
    background: isize,
    menu_name: *const u16,
    class_name: *const u16,
    icon_small: isize,
}

#[repr(C)]
#[derive(Default)]
struct Msg {
    hwnd: isize,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    pt_x: i32,
    pt_y: i32,
    private: u32,
}

const WS_POPUP: u32 = 0x8000_0000;
const WS_EX_TOPMOST: u32 = 0x0000_0008;
const WS_EX_TRANSPARENT: u32 = 0x0000_0020;
const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
const WS_EX_LAYERED: u32 = 0x0008_0000;
const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
const LWA_ALPHA: u32 = 0x2;
const WDA_EXCLUDEFROMCAPTURE: u32 = 0x11;
const SW_SHOWNOACTIVATE: i32 = 4;
const HWND_TOPMOST: isize = -1;
const SWP_NOSIZE: u32 = 0x1;
const SWP_NOMOVE: u32 = 0x2;
const SWP_NOACTIVATE: u32 = 0x10;
const SWP_SHOWWINDOW: u32 = 0x40;
const WM_DESTROY: u32 = 0x0002;
const WM_CLOSE: u32 = 0x0010;
const WM_NCHITTEST: u32 = 0x0084;
const WM_TIMER: u32 = 0x0113;
const HTTRANSPARENT: isize = -1;
const BLACK_BRUSH: i32 = 4;
const MAXIMUM_ALLOWED: u32 = 0x0200_0000;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn curtain_proc(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize {
    match msg {
        // Clicks fall through to whatever is under the curtain.
        WM_NCHITTEST => HTTRANSPARENT,
        // Another always-on-top window may have come up over it.
        WM_TIMER => {
            SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// The black window, up until dropped.
pub struct Curtain {
    hwnd: isize,
    thread: Option<JoinHandle<()>>,
}

impl Curtain {
    /// Puts a black window over `rect` (left, top, width, height in virtual-screen pixels) on the
    /// `Default` desktop. Fails, showing nothing, if the window cannot be kept out of the capture.
    pub fn raise(rect: (i32, i32, i32, i32)) -> Result<Curtain, String> {
        let (tx, rx) = mpsc::channel::<Result<isize, String>>();
        let thread = std::thread::spawn(move || unsafe { curtain_thread(rect, tx) });
        match rx.recv() {
            Ok(Ok(hwnd)) => Ok(Curtain { hwnd, thread: Some(thread) }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err("the privacy window thread ended".into())
            }
        }
    }
}

impl Drop for Curtain {
    fn drop(&mut self) {
        unsafe {
            PostMessageW(self.hwnd, WM_CLOSE, 0, 0);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

unsafe fn curtain_thread(rect: (i32, i32, i32, i32), tx: mpsc::Sender<Result<isize, String>>) {
    let desktop = OpenDesktopW(wide("Default").as_ptr(), 0, 0, MAXIMUM_ALLOWED);
    if desktop == 0 || SetThreadDesktop(desktop) == 0 {
        let _ = tx.send(Err(format!("the normal desktop could not be attached: {}", std::io::Error::last_os_error())));
        if desktop != 0 {
            CloseDesktop(desktop);
        }
        return;
    }
    let class = wide("PpmConsoleHostPrivacy");
    let instance = GetModuleHandleW(std::ptr::null());
    let wc = WndClassExW {
        size: std::mem::size_of::<WndClassExW>() as u32,
        style: 0,
        proc_: curtain_proc,
        cls_extra: 0,
        wnd_extra: 0,
        instance,
        icon: 0,
        cursor: 0,
        background: GetStockObject(BLACK_BRUSH),
        menu_name: std::ptr::null(),
        class_name: class.as_ptr(),
        icon_small: 0,
    };
    // Registering twice in one process fails harmlessly; the first registration stays.
    RegisterClassExW(&wc);
    let (x, y, w, h) = rect;
    let ex = WS_EX_TOPMOST | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE;
    let hwnd = CreateWindowExW(ex, class.as_ptr(), wide("").as_ptr(), WS_POPUP, x, y, w, h, 0, 0, instance, std::ptr::null());
    if hwnd == 0 {
        let _ = tx.send(Err(format!("the privacy window could not be created: {}", std::io::Error::last_os_error())));
        CloseDesktop(desktop);
        return;
    }
    if SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA) == 0 || SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) == 0 {
        let err = std::io::Error::last_os_error();
        DestroyWindow(hwnd);
        let _ = tx.send(Err(format!("the privacy window cannot be kept out of the capture (Windows 10 2004 or later is needed): {err}")));
        CloseDesktop(desktop);
        return;
    }
    ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    SetTimer(hwnd, 1, 500, 0);
    let _ = tx.send(Ok(hwnd));
    let mut msg = Msg::default();
    while GetMessageW(&mut msg, 0, 0, 0) > 0 {
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    CloseDesktop(desktop);
}

/// Blocks (or unblocks) the machine's own mouse and keyboard. Must be called from the thread that
/// injects the viewer's input, whose input still goes through.
pub fn block_local_input(on: bool) -> Result<(), String> {
    if unsafe { BlockInput(i32::from(on)) } == 0 {
        return Err(format!("BlockInput: {}", std::io::Error::last_os_error()));
    }
    Ok(())
}
