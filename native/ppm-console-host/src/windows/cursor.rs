//! Where the console's mouse pointer is and what it looks like, for drawing it into the pictures
//! (`cursor_overlay`). A shape is read once per cursor handle: the pointer changes shape far less
//! often than it moves.

use crate::cursor_overlay::CursorShape;

#[repr(C)]
#[derive(Default)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
#[derive(Default)]
struct CursorInfo {
    size: u32,
    flags: u32,
    cursor: isize,
    pos: Point,
}

#[repr(C)]
#[derive(Default)]
struct IconInfo {
    is_icon: i32,
    hot_x: u32,
    hot_y: u32,
    mask: isize,
    color: isize,
}

#[repr(C)]
struct Bitmap {
    kind: i32,
    width: i32,
    height: i32,
    width_bytes: i32,
    planes: u16,
    bits_pixel: u16,
    bits: *mut u8,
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

#[link(name = "user32")]
#[allow(non_snake_case)]
extern "system" {
    fn GetCursorInfo(pci: *mut CursorInfo) -> i32;
    fn GetIconInfo(hIcon: isize, piconinfo: *mut IconInfo) -> i32;
    fn GetDC(hWnd: isize) -> isize;
    fn ReleaseDC(hWnd: isize, hDC: isize) -> i32;
}

#[link(name = "gdi32")]
#[allow(non_snake_case)]
extern "system" {
    fn GetObjectW(h: isize, c: i32, pv: *mut Bitmap) -> i32;
    fn GetDIBits(hdc: isize, hbm: isize, start: u32, lines: u32, bits: *mut u8, bmi: *mut BitmapInfoHeader, usage: u32) -> i32;
    fn DeleteObject(ho: isize) -> i32;
}

/// The pointer is drawn on screen (not hidden, not suppressed for touch or pen input).
const CURSOR_SHOWING: u32 = 0x1;

#[derive(Default)]
pub struct CursorReader {
    /// The last handle read and its shape (`None` when that handle could not be read).
    cached: Option<(isize, Option<CursorShape>)>,
}

impl CursorReader {
    /// The pointer's position in virtual-screen pixels and its shape, or `None` when no pointer is
    /// shown (hidden, a touch session) or its shape cannot be read.
    pub fn current(&mut self) -> Option<(i32, i32, &CursorShape)> {
        let mut info = CursorInfo { size: std::mem::size_of::<CursorInfo>() as u32, ..Default::default() };
        if unsafe { GetCursorInfo(&mut info) } == 0 || info.flags & CURSOR_SHOWING == 0 || info.cursor == 0 {
            return None;
        }
        if self.cached.as_ref().map(|(h, _)| *h) != Some(info.cursor) {
            self.cached = Some((info.cursor, read_shape(info.cursor)));
        }
        let shape = self.cached.as_ref()?.1.as_ref()?;
        Some((info.pos.x, info.pos.y, shape))
    }
}

/// A bitmap's pixels as 32-bit BGRA rows top-down, with its size.
unsafe fn bitmap_bgra(dc: isize, bitmap: isize) -> Option<(u32, u32, Vec<u8>)> {
    let mut bm = Bitmap { kind: 0, width: 0, height: 0, width_bytes: 0, planes: 0, bits_pixel: 0, bits: std::ptr::null_mut() };
    if GetObjectW(bitmap, std::mem::size_of::<Bitmap>() as i32, &mut bm) == 0 || bm.width <= 0 || bm.height <= 0 || bm.width > 512 || bm.height > 1024 {
        return None;
    }
    let (w, h) = (bm.width as u32, bm.height as u32);
    let mut header = BitmapInfoHeader { size: 40, width: bm.width, height: -bm.height, planes: 1, bit_count: 32, compression: 0, size_image: 0, x_ppm: 0, y_ppm: 0, clr_used: 0, clr_important: 0, colors: [0; 4] };
    let mut bits = vec![0u8; (w * h * 4) as usize];
    if GetDIBits(dc, bitmap, 0, h, bits.as_mut_ptr(), &mut header, 0) != h as i32 {
        return None;
    }
    Some((w, h, bits))
}

fn read_shape(cursor: isize) -> Option<CursorShape> {
    unsafe {
        let mut icon = IconInfo::default();
        if GetIconInfo(cursor, &mut icon) == 0 {
            return None;
        }
        let dc = GetDC(0);
        let shape = if dc == 0 {
            None
        } else {
            let mask = if icon.mask != 0 { bitmap_bgra(dc, icon.mask) } else { None };
            let color = if icon.color != 0 { bitmap_bgra(dc, icon.color) } else { None };
            ReleaseDC(0, dc);
            match (mask, icon.color != 0, color) {
                // A colour cursor: its size is the colour bitmap's.
                (Some((_, _, m)), true, Some((w, h, c))) => CursorShape::from_bitmaps(w, h, icon.hot_x, icon.hot_y, Some(&c), &m),
                // Monochrome: the mask holds the AND and XOR halves, one above the other.
                (Some((w, h, m)), false, _) => CursorShape::from_bitmaps(w, h / 2, icon.hot_x, icon.hot_y, None, &m),
                _ => None,
            }
        };
        // GetIconInfo hands over copies of both bitmaps; the caller frees them.
        if icon.mask != 0 {
            DeleteObject(icon.mask);
        }
        if icon.color != 0 {
            DeleteObject(icon.color);
        }
        shape
    }
}
