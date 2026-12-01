//! Drawing the console's mouse pointer into a captured BGRA picture. Neither GDI's `BitBlt` nor
//! desktop duplication puts the pointer in the picture, so the worker draws it itself from the
//! shape Windows reports. The blending lives here, apart from the Windows calls, so it is tested
//! on any machine.

/// Larger than any cursor Windows draws (accessibility sizes reach 256x256).
pub const MAX_CURSOR_SIDE: u32 = 256;

#[derive(Debug, Clone, PartialEq)]
pub enum CursorPixels {
    /// Colour with straight alpha, BGRA rows top-down: a 32-bit cursor with an alpha channel.
    Alpha(Vec<u8>),
    /// Windows' mask form, each pixel becoming `(screen AND mask) XOR colour`: `keep` true keeps the
    /// screen under that pixel, `xor` is its BGR colour. Monochrome cursors use it (the text I-beam
    /// inverts whatever it covers, so it stays visible on black and on white), and so do colour
    /// cursors without an alpha channel.
    Mask { keep: Vec<bool>, xor: Vec<[u8; 3]> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct CursorShape {
    pub width: u32,
    pub height: u32,
    /// The pixel of the shape that sits exactly on the pointer's position.
    pub hot_x: i32,
    pub hot_y: i32,
    pub pixels: CursorPixels,
}

fn rgb(px: &[u8]) -> [u8; 3] {
    [px[0], px[1], px[2]]
}

impl CursorShape {
    /// The shape from a cursor's bitmaps, both read as 32-bit BGRA rows top-down. `color` is the
    /// colour bitmap (`width x height`), absent for a monochrome cursor; `mask` is the AND bitmap,
    /// `width x height` beside a colour bitmap and `width x 2*height` without one (the AND mask on
    /// top, the XOR mask below). A mask pixel that is not black is a set bit.
    pub fn from_bitmaps(width: u32, height: u32, hot_x: u32, hot_y: u32, color: Option<&[u8]>, mask: &[u8]) -> Option<CursorShape> {
        if width == 0 || height == 0 || width > MAX_CURSOR_SIDE || height > MAX_CURSOR_SIDE {
            return None;
        }
        let n = (width * height) as usize;
        let set = |px: &[u8]| px[0] != 0 || px[1] != 0 || px[2] != 0;
        let pixels = match color {
            Some(color) => {
                if color.len() < n * 4 || mask.len() < n * 4 {
                    return None;
                }
                let color = &color[..n * 4];
                if color.chunks_exact(4).any(|px| px[3] != 0) {
                    // An alpha channel is the whole story: Windows ignores the mask then.
                    CursorPixels::Alpha(color.to_vec())
                } else {
                    CursorPixels::Mask { keep: mask[..n * 4].chunks_exact(4).map(set).collect(), xor: color.chunks_exact(4).map(rgb).collect() }
                }
            }
            None => {
                if mask.len() < n * 8 {
                    return None;
                }
                let (and, xor) = mask[..n * 8].split_at(n * 4);
                CursorPixels::Mask { keep: and.chunks_exact(4).map(set).collect(), xor: xor.chunks_exact(4).map(|px| if set(px) { [255; 3] } else { [0; 3] }).collect() }
            }
        };
        Some(CursorShape { width, height, hot_x: hot_x.min(width - 1) as i32, hot_y: hot_y.min(height - 1) as i32, pixels })
    }

    /// Draws the shape into `frame` (BGRA, `fw x fh`) with the pointer at (`x`, `y`) in the frame's
    /// pixels; whatever falls outside the frame is cut off. The frame's alpha stays opaque.
    pub fn draw(&self, frame: &mut [u8], fw: u32, fh: u32, x: i32, y: i32) {
        if frame.len() < (fw as usize) * (fh as usize) * 4 {
            return;
        }
        let (left, top) = (x - self.hot_x, y - self.hot_y);
        for row in 0..self.height as i32 {
            let fy = top + row;
            if fy < 0 || fy >= fh as i32 {
                continue;
            }
            for col in 0..self.width as i32 {
                let fx = left + col;
                if fx < 0 || fx >= fw as i32 {
                    continue;
                }
                let i = (row * self.width as i32 + col) as usize;
                let o = (fy as usize * fw as usize + fx as usize) * 4;
                let dst = &mut frame[o..o + 4];
                match &self.pixels {
                    CursorPixels::Alpha(src) => {
                        let s = &src[i * 4..i * 4 + 4];
                        let a = s[3] as u32;
                        for c in 0..3 {
                            dst[c] = ((s[c] as u32 * a + dst[c] as u32 * (255 - a) + 127) / 255) as u8;
                        }
                    }
                    CursorPixels::Mask { keep, xor } => {
                        for c in 0..3 {
                            let under = if keep[i] { dst[c] } else { 0 };
                            dst[c] = under ^ xor[i][c];
                        }
                    }
                }
                dst[3] = 255;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(w: u32, h: u32, bgr: [u8; 3]) -> Vec<u8> {
        (0..w * h).flat_map(|_| [bgr[0], bgr[1], bgr[2], 255]).collect()
    }

    fn px(f: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
        let o = ((y * w + x) * 4) as usize;
        [f[o], f[o + 1], f[o + 2], f[o + 3]]
    }

    /// A 2x1 monochrome cursor: AND mask on top, XOR mask below, one row each.
    fn mono(and: [bool; 2], xor: [bool; 2]) -> Vec<u8> {
        let bit = |b: bool| if b { [255, 255, 255, 0] } else { [0, 0, 0, 0] };
        [bit(and[0]), bit(and[1]), bit(xor[0]), bit(xor[1])].concat()
    }

    #[test]
    fn monochrome_pixels_are_black_white_clear_or_inverted() {
        // (AND, XOR): (0,0) black, (0,1) white, (1,0) the screen, (1,1) the screen inverted.
        for (and, xor, expect) in [(false, false, [0, 0, 0]), (false, true, [255, 255, 255]), (true, false, [10, 20, 30]), (true, true, [245, 235, 225])] {
            let shape = CursorShape::from_bitmaps(2, 1, 0, 0, None, &mono([and, and], [xor, xor])).unwrap();
            let mut f = frame(4, 1, [10, 20, 30]);
            shape.draw(&mut f, 4, 1, 1, 0);
            assert_eq!(px(&f, 4, 1, 0), [expect[0], expect[1], expect[2], 255], "AND={and} XOR={xor}");
            assert_eq!(px(&f, 4, 0, 0), [10, 20, 30, 255], "left of the cursor untouched");
            assert_eq!(px(&f, 4, 3, 0), [10, 20, 30, 255], "right of the cursor untouched");
        }
    }

    #[test]
    fn an_alpha_cursor_blends_and_ignores_its_mask() {
        let color = [[0, 0, 255, 255], [0, 0, 255, 128], [9, 9, 9, 0]].concat();
        let mask = vec![255u8; 12]; // all "keep": would make a mask cursor invisible
        let shape = CursorShape::from_bitmaps(3, 1, 0, 0, Some(&color), &mask).unwrap();
        assert!(matches!(shape.pixels, CursorPixels::Alpha(_)));
        let mut f = frame(3, 1, [200, 200, 200]);
        shape.draw(&mut f, 3, 1, 0, 0);
        assert_eq!(px(&f, 3, 0, 0), [0, 0, 255, 255], "opaque");
        assert_eq!(px(&f, 3, 1, 0), [100, 100, 228, 255], "half way");
        assert_eq!(px(&f, 3, 2, 0), [200, 200, 200, 255], "fully clear");
    }

    #[test]
    fn a_colour_cursor_without_alpha_uses_its_mask() {
        let color = [[0, 255, 0, 0], [0, 0, 0, 0]].concat();
        let mask = [[0, 0, 0, 0], [255, 255, 255, 0]].concat();
        let shape = CursorShape::from_bitmaps(2, 1, 0, 0, Some(&color), &mask).unwrap();
        let mut f = frame(2, 1, [50, 60, 70]);
        shape.draw(&mut f, 2, 1, 0, 0);
        assert_eq!(px(&f, 2, 0, 0), [0, 255, 0, 255], "mask 0: the colour");
        assert_eq!(px(&f, 2, 1, 0), [50, 60, 70, 255], "mask 1 over black: the screen");
    }

    #[test]
    fn the_hot_spot_lands_on_the_pointer_and_edges_are_cut_off() {
        // 3x3 opaque white, hot spot in the middle; pointer at the frame's top-left corner.
        let color: Vec<u8> = (0..9).flat_map(|_| [255, 255, 255, 255]).collect();
        let shape = CursorShape::from_bitmaps(3, 3, 1, 1, Some(&color), &[0; 36]).unwrap();
        let mut f = frame(3, 3, [0, 0, 0]);
        shape.draw(&mut f, 3, 3, 0, 0);
        let white: Vec<(u32, u32)> = (0..3).flat_map(|y| (0..3).map(move |x| (x, y))).filter(|&(x, y)| px(&f, 3, x, y)[0] == 255).collect();
        assert_eq!(white, vec![(0, 0), (1, 0), (0, 1), (1, 1)]);
        // Entirely outside: nothing changes, nothing panics.
        let before = f.clone();
        shape.draw(&mut f, 3, 3, -50, 100);
        assert_eq!(f, before);
    }

    #[test]
    fn short_or_oversized_bitmaps_are_refused() {
        assert!(CursorShape::from_bitmaps(2, 1, 0, 0, None, &[0; 8]).is_none(), "monochrome needs two masks");
        assert!(CursorShape::from_bitmaps(2, 1, 0, 0, Some(&[0; 4]), &[0; 8]).is_none());
        assert!(CursorShape::from_bitmaps(MAX_CURSOR_SIDE + 1, 1, 0, 0, None, &[]).is_none());
        let s = CursorShape::from_bitmaps(2, 1, 9, 9, None, &[0; 16]).unwrap();
        assert_eq!((s.hot_x, s.hot_y), (1, 0), "a hot spot outside the shape is clamped into it");
    }
}
