//! BGRA (what the screen capture gives) to NV12 (what every H.264 encoder takes): a full-size Y
//! plane, then one interleaved U/V plane at half width and half height. BT.601 limited range,
//! which is what a browser's decoder assumes for an untagged stream.

/// Converts a `width` x `height` BGRA picture. Odd sizes are cut to the even size below them,
/// since chroma is sampled in 2x2 blocks; the caller configures the encoder with [`even`].
pub fn bgra_to_nv12(bgra: &[u8], width: u32, height: u32) -> Vec<u8> {
    let (w, h) = (even(width) as usize, even(height) as usize);
    let stride = width as usize * 4;
    let mut out = vec![0u8; w * h * 3 / 2];
    let (y_plane, uv_plane) = out.split_at_mut(w * h);
    for row in 0..h {
        let src = &bgra[row * stride..row * stride + w * 4];
        let dst = &mut y_plane[row * w..row * w + w];
        for (x, px) in src.chunks_exact(4).enumerate() {
            let (b, g, r) = (px[0] as i32, px[1] as i32, px[2] as i32);
            dst[x] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
        }
    }
    for row in (0..h).step_by(2) {
        for col in (0..w).step_by(2) {
            let (mut r, mut g, mut b) = (0i32, 0i32, 0i32);
            for (dy, dx) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                let i = (row + dy) * stride + (col + dx) * 4;
                b += bgra[i] as i32;
                g += bgra[i + 1] as i32;
                r += bgra[i + 2] as i32;
            }
            let (r, g, b) = (r / 4, g / 4, b / 4);
            let o = (row / 2) * w + col;
            uv_plane[o] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
            uv_plane[o + 1] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
        }
    }
    out
}

pub fn even(v: u32) -> u32 {
    v & !1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, bgr: [u8; 3]) -> Vec<u8> {
        (0..w * h).flat_map(|_| [bgr[0], bgr[1], bgr[2], 255]).collect()
    }

    #[test]
    fn white_black_and_red_land_on_the_studio_range_values() {
        let white = bgra_to_nv12(&solid(4, 2, [255, 255, 255]), 4, 2);
        assert_eq!((white[0], white[8], white[9]), (235, 128, 128));
        let black = bgra_to_nv12(&solid(4, 2, [0, 0, 0]), 4, 2);
        assert_eq!((black[0], black[8], black[9]), (16, 128, 128));
        let red = bgra_to_nv12(&solid(4, 2, [0, 0, 255]), 4, 2);
        assert_eq!((red[0], red[8], red[9]), (82, 90, 240));
    }

    #[test]
    fn odd_sizes_are_cut_to_even_and_the_layout_is_y_then_interleaved_uv() {
        let out = bgra_to_nv12(&solid(5, 3, [10, 20, 30]), 5, 3);
        assert_eq!(out.len(), 4 * 2 * 3 / 2);
        assert_eq!(even(1081), 1080);
    }
}
