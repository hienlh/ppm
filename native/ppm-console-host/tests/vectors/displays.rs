//! `displays.json`: raw `MONITORINFOEXW` records (hex) as Windows hands them over, and the display
//! list the core makes of them, in order. PPM's own viewer (`listWindowsDisplays`) must produce the
//! same ids, labels and order from the same records.

use ppm_console_host::displays::{decode_monitor_info, order, MONITOR_INFO_EX_SIZE};
use serde_json::{json, Value};

fn record(device: &str, rect: (i32, i32, i32, i32), primary: bool) -> Vec<u8> {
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

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn case(name: &str, records: Vec<Vec<u8>>) -> Value {
    let list = order(records.iter().filter_map(|r| decode_monitor_info(r)).collect());
    json!({ "name": name, "records": records.iter().map(|r| hex(r)).collect::<Vec<_>>(), "displays": list })
}

pub fn displays() -> Value {
    json!({
        "about": "MONITORINFOEXW records in enumeration order; displays = what both sides list, in order (primary first, then device name with numbers by value).",
        "cases": [
            case("two monitors, the primary enumerated second", vec![
                record(r"\\.\DISPLAY2", (-1920, 0, 0, 1080), false),
                record(r"\\.\DISPLAY1", (0, 0, 3440, 1440), true),
            ]),
            case("DISPLAY10 sorts after DISPLAY2", vec![
                record(r"\\.\DISPLAY10", (3440, 0, 5360, 1080), false),
                record(r"\\.\DISPLAY2", (-1920, 0, 0, 1080), false),
                record(r"\\.\DISPLAY3", (0, 0, 2560, 1440), true),
            ]),
            case("a session with no output: the placeholder is not a display", vec![
                record(r"\\.\WinDisc", (0, 0, 1920, 1080), true),
            ]),
            case("a repeated device is listed once", vec![
                record(r"\\.\DISPLAY1", (0, 0, 1920, 1080), true),
                record(r"\\.\DISPLAY1", (0, 0, 1920, 1080), true),
            ]),
        ]
    })
}
