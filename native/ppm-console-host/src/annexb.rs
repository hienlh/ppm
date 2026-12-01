//! Reading an H.264 Annex-B stream just far enough to check what an encoder hands over: where NAL
//! units start, their type, and whether a slice starts a new picture (`first_mb_in_slice == 0`).
//! A frame that arrives as several slices must still go to the viewer as one access unit; a
//! decoder fed one slice at a time decodes nothing (the green or black screen PPM once shipped).

pub const NAL_SLICE: u8 = 1;
pub const NAL_IDR: u8 = 5;
pub const NAL_SPS: u8 = 7;
pub const NAL_PPS: u8 = 8;
pub const NAL_AUD: u8 = 9;

/// The NAL units of `data`, without their start codes.
pub fn nal_units(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    starts
        .iter()
        .enumerate()
        .map(|(k, &s)| {
            let mut end = starts.get(k + 1).map(|n| n - 3).unwrap_or(data.len());
            // A four-byte start code leaves one zero byte at the end of the previous unit.
            while end > s && data[end - 1] == 0 {
                end -= 1;
            }
            &data[s..end]
        })
        .filter(|n| !n.is_empty())
        .collect()
}

pub fn nal_type(nal: &[u8]) -> u8 {
    nal.first().map(|b| b & 0x1f).unwrap_or(0)
}

pub fn is_slice(nal: &[u8]) -> bool {
    matches!(nal_type(nal), NAL_SLICE | NAL_IDR)
}

/// `first_mb_in_slice`, the first Exp-Golomb field after a slice's header byte. Zero means this
/// slice starts a new picture.
pub fn first_mb_in_slice(nal: &[u8]) -> Option<u32> {
    // Strip emulation-prevention bytes (00 00 03) from the few bytes needed.
    let mut rbsp = Vec::with_capacity(8);
    let mut zeros = 0;
    for &b in nal.iter().skip(1).take(16) {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        rbsp.push(b);
    }
    let bit = |i: usize| -> Option<u32> { rbsp.get(i / 8).map(|byte| ((byte >> (7 - i % 8)) & 1) as u32) };
    let mut leading = 0usize;
    while bit(leading)? == 0 {
        leading += 1;
        if leading > 31 {
            return None;
        }
    }
    let mut value = 1u32;
    for k in 0..leading {
        value = (value << 1) | bit(leading + 1 + k)?;
    }
    Some(value - 1)
}

/// How many pictures an access unit holds: the slices that start one.
pub fn pictures_in(au: &[u8]) -> usize {
    nal_units(au).iter().filter(|n| is_slice(n) && first_mb_in_slice(n) == Some(0)).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_types_and_picture_starts_are_read() {
        // SPS, PPS, then two slices of one IDR picture (first_mb 0 and 40), with 3- and 4-byte codes.
        let au = [0, 0, 0, 1, 0x67, 0x42, 0, 0, 1, 0x68, 0xce, 0, 0, 0, 1, 0x65, 0b1000_0000, 0, 0, 1, 0x65, 0x05, 0x20];
        let units = nal_units(&au);
        assert_eq!(units.iter().map(|n| nal_type(n)).collect::<Vec<_>>(), vec![NAL_SPS, NAL_PPS, NAL_IDR, NAL_IDR]);
        assert_eq!(first_mb_in_slice(units[2]), Some(0));
        assert_eq!(first_mb_in_slice(units[3]), Some(40));
        assert_eq!(pictures_in(&au), 1, "two slices, one picture");
    }
}
