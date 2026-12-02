//! Following the input desktop, and looking at what is on it.
//!
//! The worker's desktop thread re-attaches to whichever desktop receives input (Default, or the
//! secure Winlogon desktop during sign-in, lock and UAC). Capture and input both happen on that
//! thread, so they always act on the desktop the user would see. The attach code is adapted from
//! the September helper's `worker_bin/desktop_follow.rs`.
//!
//! Read-only: windows are enumerated and their processes queried; nothing is switched or changed,
//! except by `lock_workstation`, which locks the console when a viewer asks (`lock`).

use std::ffi::c_void;
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenIntegrityLevel, TOKEN_MANDATORY_LABEL, TOKEN_QUERY};
use windows::Win32::System::Threading::{OpenProcess, OpenProcessToken, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};

#[link(name = "user32")]
#[allow(non_snake_case)]
extern "system" {
    fn OpenInputDesktop(dwFlags: u32, fInherit: i32, dwDesiredAccess: u32) -> isize;
    fn SetThreadDesktop(hDesktop: isize) -> i32;
    fn CloseDesktop(hDesktop: isize) -> i32;
    fn GetUserObjectInformationW(hObj: isize, nIndex: i32, pvInfo: *mut u16, nLength: u32, lpnLengthNeeded: *mut u32) -> i32;
    fn OpenWindowStationW(lpszWinSta: *const u16, fInherit: i32, dwDesiredAccess: u32) -> isize;
    fn SetProcessWindowStation(hWinSta: isize) -> i32;
    fn EnumDesktopWindows(hDesktop: isize, lpfn: unsafe extern "system" fn(isize, isize) -> i32, lParam: isize) -> i32;
    fn IsWindowVisible(hWnd: isize) -> i32;
    fn IsIconic(hWnd: isize) -> i32;
    fn GetWindowThreadProcessId(hWnd: isize, lpdwProcessId: *mut u32) -> u32;
    fn GetWindowLongPtrW(hWnd: isize, nIndex: i32) -> isize;
    fn GetWindowRect(hWnd: isize, lpRect: *mut [i32; 4]) -> i32;
    fn GetForegroundWindow() -> isize;
    fn WindowFromPoint(point: Point) -> isize;
    fn GetAncestor(hWnd: isize, gaFlags: u32) -> isize;
    fn GetCursorPos(point: *mut Point) -> i32;
    fn LockWorkStation() -> i32;
}

/// Locks the console, as Win+L does (Windows ignores a simulated Win+L). Called on the worker's
/// desktop thread, inside the console session, while the normal desktop is the input desktop.
pub fn lock_workstation() -> Result<(), String> {
    if unsafe { LockWorkStation() } != 0 {
        Ok(())
    } else {
        Err(format!("locking the console: {}", std::io::Error::last_os_error()))
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Point {
    x: i32,
    y: i32,
}

const GA_ROOT: u32 = 2;

#[link(name = "dwmapi")]
#[allow(non_snake_case)]
extern "system" {
    fn DwmGetWindowAttribute(hwnd: isize, dwAttribute: u32, pvAttribute: *mut c_void, cbAttribute: u32) -> i32;
}

/// Every desktop-specific right (read/write objects, enumerate, journal playback, switch...).
const DESKTOP_ACCESS: u32 = 0x01FF;
const WINSTA_ALL_ACCESS: u32 = 0x037F;
const UOI_NAME: i32 = 2;
const GWL_EXSTYLE: i32 = -20;
const WS_EX_TOOLWINDOW: isize = 0x80;
const DWMWA_CLOAKED: u32 = 14;
/// Integrity RIDs: Medium = 0x2000, High (run as administrator) = 0x3000, System = 0x4000.
const HIGH_INTEGRITY_RID: u32 = 0x3000;

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Keeps the calling thread on the input desktop. One per thread; not `Send`.
pub struct DesktopFollower {
    handle: isize,
    name: Option<String>,
}

impl DesktopFollower {
    pub fn new() -> Self {
        let station = wide_null("winsta0");
        unsafe {
            let h = OpenWindowStationW(station.as_ptr(), 0, WINSTA_ALL_ACCESS);
            if h != 0 {
                SetProcessWindowStation(h);
            }
        }
        Self { handle: 0, name: None }
    }

    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// Attach to the current input desktop. Returns true when it differs from the previous one.
    /// On failure (no access, a switch in progress) the name becomes `None`.
    pub fn refresh(&mut self) -> bool {
        let fresh = unsafe { OpenInputDesktop(0, 0, DESKTOP_ACCESS) };
        if fresh == 0 {
            let changed = self.name.is_some();
            self.name = None;
            return changed;
        }
        let name = object_name(fresh);
        if name.is_some() && name == self.name {
            unsafe { CloseDesktop(fresh) };
            return false;
        }
        if unsafe { SetThreadDesktop(fresh) } == 0 {
            unsafe { CloseDesktop(fresh) };
            let changed = self.name.is_some();
            self.name = None;
            return changed;
        }
        if self.handle != 0 {
            unsafe { CloseDesktop(self.handle) };
        }
        self.handle = fresh;
        self.name = name;
        true
    }

    /// Visible windows on the attached desktop, as (process id, image path, integrity RID).
    pub fn visible_windows(&self) -> Vec<WindowOwner> {
        if self.handle == 0 {
            return Vec::new();
        }
        let mut hwnds: Vec<isize> = Vec::new();
        unsafe {
            EnumDesktopWindows(self.handle, collect_window, &mut hwnds as *mut Vec<isize> as isize);
        }
        let own_pid = std::process::id();
        let mut owners: Vec<WindowOwner> = Vec::new();
        for hwnd in hwnds {
            let Some(rect) = shows_on_screen(hwnd) else { continue };
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
            if pid == 0 || pid == own_pid || owners.iter().any(|o| o.pid == pid) {
                continue;
            }
            let mut owner = describe_process(pid);
            owner.rect = rect;
            owners.push(owner);
        }
        owners
    }
}

impl DesktopFollower {
    /// The process owning the top-level window at screen point (`x`, `y`) on the attached desktop.
    pub fn owner_at(&self, x: i32, y: i32) -> Option<WindowOwner> {
        let hwnd = unsafe { WindowFromPoint(Point { x, y }) };
        if hwnd == 0 {
            return None;
        }
        let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(if root != 0 { root } else { hwnd }, &mut pid) };
        (pid != 0).then(|| describe_process(pid))
    }

    /// The process owning the window under the mouse pointer.
    pub fn owner_under_cursor(&self) -> Option<WindowOwner> {
        let mut p = Point::default();
        if unsafe { GetCursorPos(&mut p) } == 0 {
            return None;
        }
        self.owner_at(p.x, p.y)
    }

    /// The process owning the window in front, if any. Read-only; used to tell a covered elevated
    /// window from one the user is working in.
    pub fn foreground_owner(&self) -> Option<WindowOwner> {
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd == 0 {
            return None;
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        (pid != 0).then(|| describe_process(pid))
    }
}

impl Drop for DesktopFollower {
    fn drop(&mut self) {
        if self.handle != 0 {
            unsafe { CloseDesktop(self.handle) };
        }
    }
}

#[derive(Debug, Clone)]
pub struct WindowOwner {
    pub pid: u32,
    /// Lower-case file name, e.g. `logonui.exe`; empty if the process could not be opened.
    pub image: String,
    /// Integrity RID, `None` if it could not be read.
    pub integrity: Option<u32>,
    /// Screen rectangle (left, top, right, bottom) of its first visible window.
    pub rect: [i32; 4],
}

impl WindowOwner {
    pub fn is_elevated(&self) -> bool {
        self.integrity.map(|rid| rid >= HIGH_INTEGRITY_RID).unwrap_or(false)
    }

    /// For refusing input: a window whose integrity cannot be read counts as elevated.
    pub fn may_be_elevated(&self) -> bool {
        self.integrity.map(|rid| rid >= HIGH_INTEGRITY_RID).unwrap_or(true)
    }
}

unsafe extern "system" fn collect_window(hwnd: isize, lparam: isize) -> i32 {
    let list = &mut *(lparam as *mut Vec<isize>);
    if list.len() < 4096 {
        list.push(hwnd);
    }
    1
}

/// The window's rectangle if it is something a person could see: visible, not minimised, not a
/// tool window, not cloaked by DWM, and at least partly inside the virtual screen.
fn shows_on_screen(hwnd: isize) -> Option<[i32; 4]> {
    unsafe {
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return None;
        }
        if GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & WS_EX_TOOLWINDOW != 0 {
            return None;
        }
        let mut rect = [0i32; 4];
        if GetWindowRect(hwnd, &mut rect) == 0 || rect[2] <= rect[0] || rect[3] <= rect[1] {
            return None;
        }
        let (vl, vt, vw, vh) = super::capture::virtual_screen();
        if rect[2] <= vl || rect[3] <= vt || rect[0] >= vl + vw || rect[1] >= vt + vh {
            return None;
        }
        let mut cloaked = 0u32;
        let hr = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), 4);
        (hr != 0 || cloaked == 0).then_some(rect)
    }
}

fn object_name(handle: isize) -> Option<String> {
    let mut buf = [0u16; 256];
    let mut needed = 0u32;
    let ok = unsafe { GetUserObjectInformationW(handle, UOI_NAME, buf.as_mut_ptr(), (buf.len() * 2) as u32, &mut needed) };
    if ok == 0 {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

fn describe_process(pid: u32) -> WindowOwner {
    let mut owner = WindowOwner { pid, image: String::new(), integrity: None, rect: [0; 4] };
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return owner };
        let mut path = [0u16; 1024];
        let mut len = path.len() as u32;
        if QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut len).is_ok() {
            let full = String::from_utf16_lossy(&path[..len as usize]);
            owner.image = full.rsplit('\\').next().unwrap_or("").to_ascii_lowercase();
        }
        owner.integrity = integrity_of(process);
        let _ = CloseHandle(process);
    }
    owner
}

unsafe fn integrity_of(process: HANDLE) -> Option<u32> {
    let mut token = HANDLE::default();
    OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
    let mut buf = [0u8; 256];
    let mut needed = 0u32;
    let got = GetTokenInformation(token, TokenIntegrityLevel, Some(buf.as_mut_ptr().cast()), buf.len() as u32, &mut needed);
    let _ = CloseHandle(token);
    got.ok()?;
    let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
    let sid = label.Label.Sid;
    let count = *GetSidSubAuthorityCount(sid);
    if count == 0 {
        return None;
    }
    Some(*GetSidSubAuthority(sid, (count - 1) as u32))
}
