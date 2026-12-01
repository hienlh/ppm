//! Screen capture on the thread's current desktop, of one display (or the whole virtual screen when
//! no display is known), two ways:
//! - GDI: `BitBlt` of the display's rectangle from the desktop's DC. Works on any desktop the
//!   thread is attached to; slower.
//! - DXGI Desktop Duplication of the output whose device name is the display's. Only SYSTEM gets it
//!   on the secure desktop; every desktop switch invalidates it, so it is rebuilt after each switch.
//!
//! Read-only: nothing here changes a display, a mode or a setting.

use windows::core::Interface;
use crate::displays::{decode_monitor_info, order, DisplayInfo};
use windows::core::BOOL;
use windows::Win32::Foundation::{HMODULE, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};

/// A captured picture in BGRA, with where it sits on the virtual screen.
pub struct Frame {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

#[link(name = "user32")]
#[allow(non_snake_case)]
extern "system" {
    fn GetSystemMetrics(nIndex: i32) -> i32;
    fn GetDC(hWnd: isize) -> isize;
    fn ReleaseDC(hWnd: isize, hDC: isize) -> i32;
}

#[link(name = "gdi32")]
#[allow(non_snake_case)]
extern "system" {
    fn CreateCompatibleDC(hdc: isize) -> isize;
    fn CreateDIBSection(hdc: isize, pbmi: *const BitmapInfoHeader, usage: u32, ppvBits: *mut *mut u8, hSection: isize, offset: u32) -> isize;
    fn SelectObject(hdc: isize, h: isize) -> isize;
    fn BitBlt(hdc: isize, x: i32, y: i32, cx: i32, cy: i32, hdcSrc: isize, x1: i32, y1: i32, rop: u32) -> i32;
    fn DeleteObject(ho: isize) -> i32;
    fn DeleteDC(hdc: isize) -> i32;
}

#[repr(C)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_ppm: i32,
    y_ppm: i32,
    clr_used: u32,
    clr_important: u32,
    colors: [u32; 4],
}

const SRCCOPY: u32 = 0x00CC_0020;
const CAPTUREBLT: u32 = 0x4000_0000;

/// The virtual screen: (left, top, width, height).
pub fn virtual_screen() -> (i32, i32, i32, i32) {
    unsafe { (GetSystemMetrics(76), GetSystemMetrics(77), GetSystemMetrics(78), GetSystemMetrics(79)) }
}

/// The console's monitors, decoded and ordered by `displays` (the same ids and order as PPM's viewer).
pub fn list_displays() -> Vec<DisplayInfo> {
    unsafe extern "system" fn collect(monitor: HMONITOR, _dc: HDC, _rect: *mut RECT, data: LPARAM) -> BOOL {
        let monitors = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
        monitors.push(monitor);
        BOOL(1)
    }
    let mut monitors: Vec<HMONITOR> = Vec::new();
    unsafe {
        if !EnumDisplayMonitors(None, None, Some(collect), LPARAM(&mut monitors as *mut Vec<HMONITOR> as isize)).as_bool() {
            return Vec::new();
        }
    }
    let mut found = Vec::new();
    for m in monitors {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(m, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO) }.as_bool() {
            let bytes = unsafe { std::slice::from_raw_parts(&info as *const MONITORINFOEXW as *const u8, std::mem::size_of::<MONITORINFOEXW>()) };
            if let Some(d) = decode_monitor_info(bytes) {
                found.push(d);
            }
        }
    }
    order(found)
}

/// One display's rectangle (left, top, width, height), or the whole virtual screen.
pub fn capture_gdi(rect: Option<(i32, i32, u32, u32)>) -> Result<Frame, String> {
    let (left, top, w, h) = match rect {
        Some((x, y, w, h)) => (x, y, w as i32, h as i32),
        None => virtual_screen(),
    };
    if w <= 0 || h <= 0 || w > 16_384 || h > 16_384 {
        return Err(format!("capture area is {w}x{h}"));
    }
    unsafe {
        let screen = GetDC(0);
        if screen == 0 {
            return Err("GetDC failed".into());
        }
        let mem = CreateCompatibleDC(screen);
        let header = BitmapInfoHeader {
            size: 40, width: w, height: -h, planes: 1, bit_count: 32, compression: 0,
            size_image: 0, x_ppm: 0, y_ppm: 0, clr_used: 0, clr_important: 0, colors: [0; 4],
        };
        let mut bits: *mut u8 = std::ptr::null_mut();
        let bitmap = CreateDIBSection(screen, &header, 0, &mut bits, 0, 0);
        let mut result = Err("CreateDIBSection failed".to_string());
        if mem != 0 && bitmap != 0 && !bits.is_null() {
            let old = SelectObject(mem, bitmap);
            if BitBlt(mem, 0, 0, w, h, screen, left, top, SRCCOPY | CAPTUREBLT) != 0 {
                let len = (w as usize) * (h as usize) * 4;
                let bgra = std::slice::from_raw_parts(bits, len).to_vec();
                result = Ok(Frame { left, top, width: w as u32, height: h as u32, bgra });
            } else {
                result = Err(format!("BitBlt failed: {}", std::io::Error::last_os_error()));
            }
            SelectObject(mem, old);
        }
        if bitmap != 0 {
            DeleteObject(bitmap);
        }
        if mem != 0 {
            DeleteDC(mem);
        }
        ReleaseDC(0, screen);
        result
    }
}

pub struct Duplication {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    dup: IDXGIOutputDuplication,
    left: i32,
    top: i32,
    staging: Option<(u32, u32, ID3D11Texture2D)>,
}

impl Duplication {
    /// Duplicate the output whose device name is `device` (`\\.\DISPLAY1`), or the first output
    /// attached to the desktop when `device` is `None`. Must run on the thread attached to the
    /// input desktop.
    pub fn open(device: Option<&str>) -> Result<Self, String> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(|e| format!("CreateDXGIFactory1: {e}"))?;
            let mut i = 0;
            while let Ok(adapter) = factory.EnumAdapters1(i) {
                i += 1;
                let mut j = 0;
                while let Ok(output) = adapter.EnumOutputs(j) {
                    j += 1;
                    let desc = output.GetDesc().map_err(|e| format!("output desc: {e}"))?;
                    if !desc.AttachedToDesktop.as_bool() {
                        continue;
                    }
                    let name_len = desc.DeviceName.iter().position(|&u| u == 0).unwrap_or(desc.DeviceName.len());
                    let name = String::from_utf16_lossy(&desc.DeviceName[..name_len]);
                    if device.is_some_and(|d| !d.eq_ignore_ascii_case(&name)) {
                        continue;
                    }
                    return Self::on(&adapter, output.cast().map_err(|e| format!("IDXGIOutput1: {e}"))?, desc.DesktopCoordinates.left, desc.DesktopCoordinates.top);
                }
            }
            Err(match device {
                Some(d) => format!("no output named {d} attached to the desktop"),
                None => "no output attached to the desktop".into(),
            })
        }
    }

    unsafe fn on(adapter: &IDXGIAdapter1, output: IDXGIOutput1, left: i32, top: i32) -> Result<Self, String> {
        let mut device = None;
        let mut context = None;
        D3D11CreateDevice(adapter, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context))
            .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
        let device: ID3D11Device = device.ok_or("no D3D11 device")?;
        let context = context.ok_or("no D3D11 context")?;
        let dup = output.DuplicateOutput(&device).map_err(|e| format!("DuplicateOutput: {e}"))?;
        Ok(Self { device, context, dup, left, top, staging: None })
    }

    /// The next changed frame, `Ok(None)` if nothing changed within `timeout_ms`. An error means
    /// the duplication is gone (desktop switch, mode change) and must be reopened.
    pub fn next(&mut self, timeout_ms: u32) -> Result<Option<Frame>, String> {
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;
            if let Err(e) = self.dup.AcquireNextFrame(timeout_ms, &mut info, &mut resource) {
                if e.code() == DXGI_ERROR_WAIT_TIMEOUT {
                    return Ok(None);
                }
                return Err(format!("AcquireNextFrame: {e}"));
            }
            let frame = self.copy(resource);
            let _ = self.dup.ReleaseFrame();
            frame.map(Some)
        }
    }

    unsafe fn copy(&mut self, resource: Option<IDXGIResource>) -> Result<Frame, String> {
        let texture: ID3D11Texture2D = resource.ok_or("no frame resource")?.cast().map_err(|e| format!("texture: {e}"))?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        texture.GetDesc(&mut desc);
        if desc.Format != windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM {
            // An HDR desktop hands out 16-bit floats; reading them as BGRA gives garbage.
            return Err(format!("desktop format {:?} is not 8-bit BGRA; use GDI", desc.Format));
        }
        let (w, h) = (desc.Width, desc.Height);
        if self.staging.as_ref().map(|(sw, sh, _)| (*sw, *sh)) != Some((w, h)) {
            let staging_desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: desc.Format,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut staging = None;
            self.device.CreateTexture2D(&staging_desc, None, Some(&mut staging)).map_err(|e| format!("staging: {e}"))?;
            self.staging = Some((w, h, staging.ok_or("no staging texture")?));
        }
        let (_, _, staging) = self.staging.as_ref().ok_or("no staging texture")?;
        self.context.CopyResource(staging, &texture);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        self.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).map_err(|e| format!("Map: {e}"))?;
        let row = (w * 4) as usize;
        let mut bgra = vec![0u8; row * h as usize];
        for y in 0..h as usize {
            let src = std::slice::from_raw_parts((mapped.pData as *const u8).add(y * mapped.RowPitch as usize), row);
            bgra[y * row..(y + 1) * row].copy_from_slice(src);
        }
        self.context.Unmap(staging, 0);
        Ok(Frame { left: self.left, top: self.top, width: w, height: h, bgra })
    }
}
