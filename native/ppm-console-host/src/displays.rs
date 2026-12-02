//! The console's monitors, named and ordered exactly as PPM's own viewer names them
//! (`src/services/remote-desktop/remote-desktop-displays-win32.ts`), so a display picked in one is
//! the same display in the other: the id is the Windows device name (`\\.\DISPLAY1`), the label
//! `Display 1`, the primary first and then by device name with numbers compared as numbers.
//! Coordinates are physical pixels on the virtual screen (the worker is per-monitor DPI aware).

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct DisplayInfo {
    pub id: String,
    pub label: String,
    pub primary: bool,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// `MONITORINFOEXW`: `MONITORINFO` (40 bytes) then `WCHAR szDevice[32]`.
pub const MONITOR_INFO_EX_SIZE: usize = 104;

/// Windows' stand-in for a session with no output at all (`\\.\WinDisc`, or a bare `WinDisc`).
/// Capturing it gives a blank picture, so it is never offered as a display.
pub fn is_placeholder(device: &str) -> bool {
    let name = device.strip_prefix(r"\\.\").unwrap_or(device);
    name.eq_ignore_ascii_case("WinDisc")
}

/// `\\.\DISPLAY2` is labelled `Display 2`; any other name is shown as it is.
pub fn label_for(device: &str) -> String {
    match device.get(..11) {
        Some(prefix) if prefix.eq_ignore_ascii_case(r"\\.\DISPLAY") => format!("Display {}", &device[11..]),
        _ => device.to_string(),
    }
}

/// Decodes a `MONITORINFOEXW`; `None` for a placeholder, an empty name or an empty rectangle.
pub fn decode_monitor_info(b: &[u8]) -> Option<DisplayInfo> {
    if b.len() < MONITOR_INFO_EX_SIZE {
        return None;
    }
    let i32_at = |o: usize| i32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
    let (x, y) = (i32_at(4), i32_at(8));
    let (width, height) = (i32_at(12) - x, i32_at(16) - y);
    let flags = u32::from_le_bytes([b[36], b[37], b[38], b[39]]);
    let units: Vec<u16> = b[40..MONITOR_INFO_EX_SIZE].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0).collect();
    let device = String::from_utf16_lossy(&units);
    if device.is_empty() || width <= 0 || height <= 0 || is_placeholder(&device) {
        return None;
    }
    Some(DisplayInfo { label: label_for(&device), id: device, primary: flags & 1 != 0, x, y, width: width as u32, height: height as u32 })
}

/// Compares two device names the way JavaScript's `localeCompare(…, "en", { numeric: true })`
/// does for these names: runs of digits by value, everything else letter by letter ignoring case.
fn compare_names(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    fn chunks(s: &str) -> Vec<(bool, String)> {
        let mut out: Vec<(bool, String)> = Vec::new();
        for c in s.chars() {
            let digit = c.is_ascii_digit();
            match out.last_mut() {
                Some((d, run)) if *d == digit => run.push(c),
                _ => out.push((digit, c.to_string())),
            }
        }
        out
    }
    let (x, y) = (chunks(a), chunks(b));
    for (p, q) in x.iter().zip(&y) {
        let o = match (p.0, q.0) {
            (true, true) => {
                let (m, n) = (p.1.trim_start_matches('0'), q.1.trim_start_matches('0'));
                m.len().cmp(&n.len()).then_with(|| m.cmp(n))
            }
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            _ => p.1.to_lowercase().cmp(&q.1.to_lowercase()),
        };
        if o != Ordering::Equal {
            return o;
        }
    }
    x.len().cmp(&y.len())
}

/// Drops repeated ids (the first wins), then orders: the primary first, then by device name.
pub fn order(displays: Vec<DisplayInfo>) -> Vec<DisplayInfo> {
    let mut out: Vec<DisplayInfo> = Vec::new();
    for d in displays {
        if !out.iter().any(|e| e.id == d.id) {
            out.push(d);
        }
    }
    out.sort_by(|a, b| b.primary.cmp(&a.primary).then_with(|| compare_names(&a.id, &b.id)));
    out
}

/// Which display to show: the one asked for if it is still there, else the primary, else the first.
pub fn pick<'a>(displays: &'a [DisplayInfo], wanted: Option<&str>) -> Option<(usize, &'a DisplayInfo)> {
    let found = wanted.and_then(|w| displays.iter().position(|d| d.id == w));
    let index = found.or_else(|| displays.iter().position(|d| d.primary)).or(if displays.is_empty() { None } else { Some(0) })?;
    Some((index, &displays[index]))
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn monitor_info(device: &str, rect: (i32, i32, i32, i32), primary: bool) -> Vec<u8> {
        let mut b = vec![0u8; MONITOR_INFO_EX_SIZE];
        b[0..4].copy_from_slice(&(MONITOR_INFO_EX_SIZE as u32).to_le_bytes());
        for (i, v) in [rect.0, rect.1, rect.2, rect.3].iter().enumerate() {
            b[4 + i * 4..8 + i * 4].copy_from_slice(&v.to_le_bytes());
        }
        b[36..40].copy_from_slice(&(primary as u32).to_le_bytes());
        for (i, u) in device.encode_utf16().enumerate() {
            b[40 + i * 2..42 + i * 2].copy_from_slice(&u.to_le_bytes());
        }
        b
    }

    #[test]
    fn decodes_a_monitor_left_of_the_primary_and_drops_placeholders() {
        let d = decode_monitor_info(&monitor_info(r"\\.\DISPLAY2", (-1920, 0, 0, 1080), false)).unwrap();
        assert_eq!(d, DisplayInfo { id: r"\\.\DISPLAY2".into(), label: "Display 2".into(), primary: false, x: -1920, y: 0, width: 1920, height: 1080 });
        assert!(decode_monitor_info(&monitor_info(r"\\.\WinDisc", (0, 0, 1920, 1080), true)).is_none());
        assert!(decode_monitor_info(&monitor_info("WinDisc", (0, 0, 1920, 1080), true)).is_none());
        assert!(decode_monitor_info(&monitor_info(r"\\.\DISPLAY1", (0, 0, 0, 1080), true)).is_none(), "empty rectangle");
        assert!(decode_monitor_info(&[0u8; 40]).is_none());
    }

    #[test]
    fn orders_like_the_ppm_viewer_primary_first_then_numbers_by_value() {
        let d = |id: &str, primary: bool| DisplayInfo { id: id.into(), label: label_for(id), primary, x: 0, y: 0, width: 1, height: 1 };
        let got = order(vec![d(r"\\.\DISPLAY10", false), d(r"\\.\DISPLAY2", false), d(r"\\.\DISPLAY3", true), d(r"\\.\DISPLAY2", false), d(r"\\.\DISPLAY1", false)]);
        let ids: Vec<&str> = got.iter().map(|x| x.id.as_str()).collect();
        assert_eq!(ids, vec![r"\\.\DISPLAY3", r"\\.\DISPLAY1", r"\\.\DISPLAY2", r"\\.\DISPLAY10"]);
    }

    #[test]
    fn picks_the_asked_display_then_the_primary() {
        let d = |id: &str, primary: bool| DisplayInfo { id: id.into(), label: label_for(id), primary, x: 0, y: 0, width: 1, height: 1 };
        let list = order(vec![d(r"\\.\DISPLAY1", true), d(r"\\.\DISPLAY2", false)]);
        assert_eq!(pick(&list, Some(r"\\.\DISPLAY2")).unwrap().0, 1);
        assert_eq!(pick(&list, Some(r"\\.\DISPLAY9")).unwrap().0, 0, "unplugged: back to the primary");
        assert_eq!(pick(&list, None).unwrap().1.id, r"\\.\DISPLAY1");
        assert!(pick(&[], None).is_none());
    }
}
