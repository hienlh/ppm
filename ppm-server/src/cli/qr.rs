//! Dependency-free ISO/IEC 18004 QR Code (ECC Level L, Byte mode, versions 1–40) and
//! `qrcode-terminal`-compatible terminal renderer (`small: false` for `ppm status`,
//! `small: true` for `ppm start`).

const ECC_LEVEL_L: u32 = 1;
const MODE_8BIT_BYTE: u32 = 4;
const PAD0: u8 = 0xEC;
const PAD1: u8 = 0x11;

/// ECC Level L Reed-Solomon block definitions for QR versions 1..=40:
/// each entry is `[(count, total_count, data_count), ...]` (at most 2 groups).
const RS_BLOCKS_L: [&[(usize, usize, usize)]; 40] = [
    &[(1, 26, 19)],
    &[(1, 44, 34)],
    &[(1, 70, 55)],
    &[(1, 100, 80)],
    &[(1, 134, 108)],
    &[(2, 86, 68)],
    &[(2, 98, 78)],
    &[(2, 121, 97)],
    &[(2, 146, 116)],
    &[(2, 86, 68), (2, 87, 69)],
    &[(4, 101, 81)],
    &[(2, 116, 92), (2, 117, 93)],
    &[(4, 133, 107)],
    &[(3, 145, 115), (1, 146, 116)],
    &[(5, 109, 87), (1, 110, 88)],
    &[(5, 122, 98), (1, 123, 99)],
    &[(1, 135, 107), (5, 136, 108)],
    &[(5, 150, 120), (1, 151, 121)],
    &[(3, 141, 113), (4, 142, 114)],
    &[(3, 135, 107), (5, 136, 108)],
    &[(4, 144, 116), (4, 145, 117)],
    &[(2, 139, 111), (7, 140, 112)],
    &[(4, 151, 121), (5, 152, 122)],
    &[(6, 147, 117), (4, 148, 118)],
    &[(8, 132, 106), (4, 133, 107)],
    &[(10, 142, 114), (2, 143, 115)],
    &[(8, 152, 122), (4, 153, 123)],
    &[(3, 147, 117), (10, 148, 118)],
    &[(7, 146, 116), (7, 147, 117)],
    &[(5, 145, 115), (10, 146, 116)],
    &[(13, 145, 115), (3, 146, 116)],
    &[(17, 145, 115)],
    &[(17, 145, 115), (1, 146, 116)],
    &[(13, 145, 115), (6, 146, 116)],
    &[(12, 151, 121), (7, 152, 122)],
    &[(6, 151, 121), (14, 152, 122)],
    &[(17, 152, 122), (4, 153, 123)],
    &[(4, 152, 122), (18, 153, 123)],
    &[(20, 147, 117), (4, 148, 118)],
    &[(19, 148, 118), (6, 149, 119)],
];

const PATTERN_POSITIONS: [&[usize]; 40] = [
    &[],
    &[6, 18],
    &[6, 22],
    &[6, 26],
    &[6, 30],
    &[6, 34],
    &[6, 22, 38],
    &[6, 24, 42],
    &[6, 26, 46],
    &[6, 28, 50],
    &[6, 30, 54],
    &[6, 32, 58],
    &[6, 34, 62],
    &[6, 26, 46, 66],
    &[6, 26, 48, 70],
    &[6, 26, 50, 74],
    &[6, 30, 54, 78],
    &[6, 30, 56, 82],
    &[6, 30, 58, 86],
    &[6, 34, 62, 90],
    &[6, 28, 50, 72, 94],
    &[6, 26, 50, 74, 98],
    &[6, 30, 54, 78, 102],
    &[6, 28, 54, 80, 106],
    &[6, 32, 58, 84, 110],
    &[6, 30, 58, 86, 114],
    &[6, 34, 62, 90, 118],
    &[6, 26, 50, 74, 98, 122],
    &[6, 30, 54, 78, 102, 126],
    &[6, 26, 52, 78, 104, 130],
    &[6, 30, 56, 82, 108, 134],
    &[6, 34, 60, 86, 112, 138],
    &[6, 30, 58, 86, 114, 142],
    &[6, 34, 62, 90, 118, 146],
    &[6, 30, 54, 78, 102, 126, 150],
    &[6, 24, 50, 76, 102, 128, 154],
    &[6, 28, 54, 80, 106, 132, 158],
    &[6, 32, 58, 84, 110, 136, 162],
    &[6, 26, 54, 82, 110, 138, 166],
    &[6, 30, 58, 86, 114, 142, 170],
];

struct GfTables {
    exp: [u8; 256],
    log: [u8; 256],
}

fn gf_tables() -> &'static GfTables {
    static TABLES: std::sync::OnceLock<GfTables> = std::sync::OnceLock::new();
    TABLES.get_or_init(|| {
        let mut exp = [0u8; 256];
        let mut log = [0u8; 256];
        for (i, slot) in exp.iter_mut().enumerate().take(8) {
            *slot = 1u8 << i;
        }
        for i in 8..256 {
            exp[i] = exp[i - 4] ^ exp[i - 5] ^ exp[i - 6] ^ exp[i - 8];
        }
        for i in 0..255 {
            log[exp[i] as usize] = i as u8;
        }
        GfTables { exp, log }
    })
}

fn gexp(mut n: i32) -> u8 {
    while n < 0 {
        n += 255;
    }
    while n >= 256 {
        n -= 255;
    }
    gf_tables().exp[n as usize]
}

fn glog(n: u8) -> i32 {
    debug_assert!(n >= 1);
    gf_tables().log[n as usize] as i32
}

fn poly_trim(num: &[u8], shift: usize) -> Vec<u8> {
    let offset = num.iter().position(|&b| b != 0).unwrap_or(num.len());
    let mut out = Vec::with_capacity(num.len() - offset + shift);
    out.extend_from_slice(&num[offset..]);
    out.resize(out.len() + shift, 0);
    out
}

fn poly_mul(a: &[u8], b: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; a.len() + b.len() - 1];
    for (i, &av) in a.iter().enumerate() {
        for (j, &bv) in b.iter().enumerate() {
            out[i + j] ^= gexp(glog(av) + glog(bv));
        }
    }
    poly_trim(&out, 0)
}

fn poly_mod(mut num: Vec<u8>, divisor: &[u8]) -> Vec<u8> {
    while num.len() >= divisor.len() {
        let ratio = glog(num[0]) - glog(divisor[0]);
        for (x, &dv) in divisor.iter().enumerate() {
            num[x] ^= gexp(glog(dv) + ratio);
        }
        num = poly_trim(&num, 0);
    }
    num
}

fn ec_poly(ec_len: usize) -> Vec<u8> {
    let mut a = vec![1u8];
    for i in 0..ec_len {
        a = poly_mul(&a, &[1, gexp(i as i32)]);
    }
    a
}

fn bch_digit(mut data: u32) -> i32 {
    let mut d = 0;
    while data != 0 {
        d += 1;
        data >>= 1;
    }
    d
}

fn bch_type_info(data: u32) -> u32 {
    const G15: u32 = (1 << 10) | (1 << 8) | (1 << 5) | (1 << 4) | (1 << 2) | (1 << 1) | 1;
    const G15_MASK: u32 = (1 << 14) | (1 << 12) | (1 << 10) | (1 << 4) | (1 << 1);
    let mut d = data << 10;
    while bch_digit(d) - bch_digit(G15) >= 0 {
        d ^= G15 << (bch_digit(d) - bch_digit(G15));
    }
    ((data << 10) | d) ^ G15_MASK
}

fn bch_type_number(data: u32) -> u32 {
    const G18: u32 =
        (1 << 12) | (1 << 11) | (1 << 10) | (1 << 9) | (1 << 8) | (1 << 5) | (1 << 2) | 1;
    let mut d = data << 12;
    while bch_digit(d) - bch_digit(G18) >= 0 {
        d ^= G18 << (bch_digit(d) - bch_digit(G18));
    }
    (data << 12) | d
}

fn length_in_bits(version: usize) -> usize {
    if version < 10 {
        8
    } else {
        16
    }
}

fn rs_blocks_for(version: usize) -> Vec<(usize, usize)> {
    let mut list = Vec::new();
    for &(count, total, data) in RS_BLOCKS_L[version - 1] {
        for _ in 0..count {
            list.push((total, data));
        }
    }
    list
}

struct BitBuf {
    bytes: Vec<u8>,
    bit_len: usize,
}

impl BitBuf {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            bit_len: 0,
        }
    }
    fn put(&mut self, num: u32, length: usize) {
        for i in 0..length {
            self.put_bit(((num >> (length - i - 1)) & 1) == 1);
        }
    }
    fn put_bit(&mut self, bit: bool) {
        let idx = self.bit_len / 8;
        if self.bytes.len() <= idx {
            self.bytes.push(0);
        }
        if bit {
            self.bytes[idx] |= 0x80 >> (self.bit_len % 8);
        }
        self.bit_len += 1;
    }
}

fn create_data(version: usize, input: &[u8]) -> Vec<u8> {
    let blocks = rs_blocks_for(version);
    let mut buf = BitBuf::new();
    buf.put(MODE_8BIT_BYTE, 4);
    buf.put(input.len() as u32, length_in_bits(version));
    for &b in input {
        buf.put(b as u32, 8);
    }
    let total_data_bytes: usize = blocks.iter().map(|&(_, dc)| dc).sum();
    let max_bits = total_data_bytes * 8;
    if buf.bit_len + 4 <= max_bits {
        buf.put(0, 4);
    }
    while buf.bit_len % 8 != 0 {
        buf.put_bit(false);
    }
    loop {
        if buf.bit_len >= max_bits {
            break;
        }
        buf.put(PAD0 as u32, 8);
        if buf.bit_len >= max_bits {
            break;
        }
        buf.put(PAD1 as u32, 8);
    }

    let mut offset = 0usize;
    let mut max_dc = 0usize;
    let mut max_ec = 0usize;
    let mut dcdata = Vec::with_capacity(blocks.len());
    let mut ecdata = Vec::with_capacity(blocks.len());

    for &(total, dc_count) in &blocks {
        let ec_count = total - dc_count;
        max_dc = max_dc.max(dc_count);
        max_ec = max_ec.max(ec_count);
        let slice = buf.bytes[offset..offset + dc_count].to_vec();
        offset += dc_count;

        let rs_poly = ec_poly(ec_count);
        let raw_poly = poly_trim(&slice, rs_poly.len() - 1);
        let mod_poly = poly_mod(raw_poly, &rs_poly);
        let ec_len = rs_poly.len() - 1;
        let mut ec = vec![0u8; ec_len];
        for (x, slot) in ec.iter_mut().enumerate() {
            let idx = x as isize + mod_poly.len() as isize - ec_len as isize;
            *slot = if idx >= 0 { mod_poly[idx as usize] } else { 0 };
        }
        dcdata.push(slice);
        ecdata.push(ec);
    }

    let total_code_count: usize = blocks.iter().map(|&(t, _)| t).sum();
    let mut out = Vec::with_capacity(total_code_count);
    for z in 0..max_dc {
        for blk in &dcdata {
            if z < blk.len() {
                out.push(blk[z]);
            }
        }
    }
    for z in 0..max_ec {
        for blk in &ecdata {
            if z < blk.len() {
                out.push(blk[z]);
            }
        }
    }
    out
}

fn mask_bit(pattern: u32, i: usize, j: usize) -> bool {
    match pattern {
        0 => (i + j) % 2 == 0,
        1 => i % 2 == 0,
        2 => j % 3 == 0,
        3 => (i + j) % 3 == 0,
        4 => ((i / 2) + (j / 3)) % 2 == 0,
        5 => (i * j) % 2 + (i * j) % 3 == 0,
        6 => ((i * j) % 2 + (i * j) % 3) % 2 == 0,
        7 => ((i * j) % 3 + (i + j) % 2) % 2 == 0,
        _ => false,
    }
}

fn build_matrix(version: usize, data: &[u8], test: bool, mask_pattern: u32) -> Vec<Vec<bool>> {
    let n = version * 4 + 17;
    let mut modules: Vec<Vec<Option<bool>>> = vec![vec![None; n]; n];

    let setup_probe = |m: &mut [Vec<Option<bool>>], row: isize, col: isize| {
        for r in -1..=7isize {
            if row + r < 0 || (row + r) as usize >= n {
                continue;
            }
            for c in -1..=7isize {
                if col + c < 0 || (col + c) as usize >= n {
                    continue;
                }
                let dark = ((0..=6).contains(&r) && (c == 0 || c == 6))
                    || ((0..=6).contains(&c) && (r == 0 || r == 6))
                    || ((2..=4).contains(&r) && (2..=4).contains(&c));
                m[(row + r) as usize][(col + c) as usize] = Some(dark);
            }
        }
    };
    setup_probe(&mut modules, 0, 0);
    setup_probe(&mut modules, (n - 7) as isize, 0);
    setup_probe(&mut modules, 0, (n - 7) as isize);

    // Alignment patterns
    let pos = PATTERN_POSITIONS[version - 1];
    for &row in pos {
        for &col in pos {
            if modules[row][col].is_some() {
                continue;
            }
            for r in -2..=2isize {
                for c in -2..=2isize {
                    let dark = r.abs() == 2 || c.abs() == 2 || (r == 0 && c == 0);
                    modules[(row as isize + r) as usize][(col as isize + c) as usize] = Some(dark);
                }
            }
        }
    }

    // Timing patterns
    for r in 8..n - 8 {
        if modules[r][6].is_none() {
            modules[r][6] = Some(r % 2 == 0);
        }
    }
    for c in 8..n - 8 {
        if modules[6][c].is_none() {
            modules[6][c] = Some(c % 2 == 0);
        }
    }

    // Format info
    let bits = bch_type_info((ECC_LEVEL_L << 3) | mask_pattern);
    for v in 0..15usize {
        let dark = !test && ((bits >> v) & 1) == 1;
        if v < 6 {
            modules[v][8] = Some(dark);
        } else if v < 8 {
            modules[v + 1][8] = Some(dark);
        } else {
            modules[n - 15 + v][8] = Some(dark);
        }
    }
    for h in 0..15usize {
        let dark = !test && ((bits >> h) & 1) == 1;
        if h < 8 {
            modules[8][n - h - 1] = Some(dark);
        } else if h < 9 {
            modules[8][15 - h] = Some(dark);
        } else {
            modules[8][15 - h - 1] = Some(dark);
        }
    }
    modules[n - 8][8] = Some(!test);

    // Version info (version >= 7)
    if version >= 7 {
        let vbits = bch_type_number(version as u32);
        for i in 0..18usize {
            let dark = !test && ((vbits >> i) & 1) == 1;
            modules[i / 3][i % 3 + n - 11] = Some(dark);
            modules[i % 3 + n - 11][i / 3] = Some(dark);
        }
    }

    // Map data bits with mask
    let mut inc: isize = -1;
    let mut row: isize = (n - 1) as isize;
    let mut bit_idx: i32 = 7;
    let mut byte_idx: usize = 0;
    let mut col: isize = (n - 1) as isize;
    while col > 0 {
        if col == 6 {
            col -= 1;
        }
        loop {
            for c in 0..2isize {
                let cc = (col - c) as usize;
                let rr = row as usize;
                if modules[rr][cc].is_none() {
                    let mut dark = false;
                    if byte_idx < data.len() {
                        dark = ((data[byte_idx] >> bit_idx) & 1) == 1;
                    }
                    if mask_bit(mask_pattern, rr, cc) {
                        dark = !dark;
                    }
                    modules[rr][cc] = Some(dark);
                    bit_idx -= 1;
                    if bit_idx == -1 {
                        byte_idx += 1;
                        bit_idx = 7;
                    }
                }
            }
            row += inc;
            if row < 0 || row as usize >= n {
                row -= inc;
                inc = -inc;
                break;
            }
        }
        col -= 2;
    }

    modules
        .into_iter()
        .map(|r| r.into_iter().map(|c| c.unwrap_or(false)).collect())
        .collect()
}

/// Exact `QRUtil.getLostPoint` penalty score from `qrcode-terminal` so mask selection matches TS.
fn lost_point(m: &[Vec<bool>]) -> f64 {
    let n = m.len();
    let mut lost = 0.0f64;

    // Level 1
    for row in 0..n {
        for col in 0..n {
            let mut same = 0i32;
            let dark = m[row][col];
            for r in -1..=1isize {
                let rr = row as isize + r;
                if rr < 0 || rr as usize >= n {
                    continue;
                }
                for c in -1..=1isize {
                    let cc = col as isize + c;
                    if cc < 0 || cc as usize >= n || (r == 0 && c == 0) {
                        continue;
                    }
                    if dark == m[rr as usize][cc as usize] {
                        same += 1;
                    }
                }
            }
            if same > 5 {
                lost += (3 + same - 5) as f64;
            }
        }
    }

    // Level 2
    for row in 0..n - 1 {
        for col in 0..n - 1 {
            let count = (m[row][col] as u8)
                + (m[row + 1][col] as u8)
                + (m[row][col + 1] as u8)
                + (m[row + 1][col + 1] as u8);
            if count == 0 || count == 4 {
                lost += 3.0;
            }
        }
    }

    // Level 3
    for row in 0..n {
        for col in 0..n - 6 {
            if m[row][col]
                && !m[row][col + 1]
                && m[row][col + 2]
                && m[row][col + 3]
                && m[row][col + 4]
                && !m[row][col + 5]
                && m[row][col + 6]
            {
                lost += 40.0;
            }
        }
    }
    for col in 0..n {
        for row in 0..n - 6 {
            if m[row][col]
                && !m[row + 1][col]
                && m[row + 2][col]
                && m[row + 3][col]
                && m[row + 4][col]
                && !m[row + 5][col]
                && m[row + 6][col]
            {
                lost += 40.0;
            }
        }
    }

    // Level 4
    let mut dark_count = 0usize;
    for row in m {
        for &cell in row {
            if cell {
                dark_count += 1;
            }
        }
    }
    let ratio = ((100.0 * dark_count as f64) / (n as f64) / (n as f64) - 50.0).abs() / 5.0;
    lost += ratio * 10.0;
    lost
}

/// Encodes `input` into a QR code module grid (true = dark, false = light) matching
/// `qrcode-terminal`'s ECC Level L encoder. Returns `None` if `input` exceeds version 40 capacity.
pub(crate) fn encode_qr(input: &str) -> Option<Vec<Vec<bool>>> {
    let bytes = input.as_bytes();
    let mut chosen = None;
    for version in 1..=40usize {
        let total_data: usize = rs_blocks_for(version).iter().map(|&(_, dc)| dc).sum();
        let bit_len = 4 + length_in_bits(version) + bytes.len() * 8;
        if bit_len <= total_data * 8 {
            chosen = Some(version);
            break;
        }
    }
    let version = chosen?;
    let data = create_data(version, bytes);
    let mut best_pattern = 0u32;
    let mut min_lost = f64::INFINITY;
    for pat in 0..8u32 {
        let test_m = build_matrix(version, &data, true, pat);
        let score = lost_point(&test_m);
        if pat == 0 || score < min_lost {
            min_lost = score;
            best_pattern = pat;
        }
    }
    Some(build_matrix(version, &data, false, best_pattern))
}

/// Renders `input` identically to `qrcode-terminal`'s `generate(input, { small })`.
pub(crate) fn render_terminal_qr(input: &str, small: bool) -> Option<String> {
    let mut modules = encode_qr(input)?;
    let n = modules.len();
    let mut out = String::new();
    if small {
        let odd_row = n % 2 == 1;
        if odd_row {
            modules.push(vec![false; n]);
        }
        let border_top: String = "▄".repeat(n + 2);
        let border_bottom: String = "▀".repeat(n + 2);
        out.push_str(&border_top);
        out.push('\n');
        for row in (0..n).step_by(2) {
            out.push('█');
            for col in 0..n {
                let top = modules[row][col];
                let bot = modules[row + 1][col];
                out.push(match (top, bot) {
                    (false, false) => '█',
                    (false, true) => '▀',
                    (true, false) => '▄',
                    (true, true) => ' ',
                });
            }
            out.push('█');
            out.push('\n');
        }
        if !odd_row {
            out.push_str(&border_bottom);
        }
    } else {
        const BLACK: &str = "\x1b[40m  \x1b[0m";
        const WHITE: &str = "\x1b[47m  \x1b[0m";
        let border = WHITE.repeat(n + 2);
        out.push_str(&border);
        out.push('\n');
        for row in &modules {
            out.push_str(WHITE);
            for &dark in row {
                out.push_str(if dark { BLACK } else { WHITE });
            }
            out.push_str(WHITE);
            out.push('\n');
        }
        out.push_str(&border);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_share_url_with_valid_finder_patterns_and_terminal_render() {
        let url = "https://example-share.trycloudflare.com";
        let m = encode_qr(url).expect("should encode URL");
        let n = m.len();
        assert!(n >= 29 && (n - 17) % 4 == 0);
        // Top-left 7x7 finder pattern outer ring & 3x3 dark center
        for i in 0..7 {
            assert!(m[0][i] && m[6][i] && m[i][0] && m[i][6]);
        }
        for r in 2..=4 {
            for c in 2..=4 {
                assert!(m[r][c]);
            }
        }
        // Full-size terminal render matches qrcode-terminal ANSI structure
        let full = render_terminal_qr(url, false).unwrap();
        let lines: Vec<&str> = full.lines().collect();
        assert_eq!(lines.len(), n + 2);
        assert!(full.contains("\x1b[40m  \x1b[0m"));
        assert!(full.contains("\x1b[47m  \x1b[0m"));

        // Compact render produces Unicode half-blocks
        let small = render_terminal_qr(url, true).unwrap();
        assert!(small.starts_with('▄'));
        assert!(small.contains('█'));
    }
}
