//! The core and PPM's own Remote Desktop must name and order displays identically, so a display
//! picked in one is the same display in the other. The rules PPM uses live in
//! `src/services/remote-desktop/remote-desktop-displays-win32.ts`; this pins the lines that decide
//! them, so changing either side without the other fails here (the shared `displays.json` vector
//! checks the outcome).

use std::path::PathBuf;

#[test]
fn ppm_names_and_orders_displays_the_way_the_core_does() {
    let ts = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../src/services/remote-desktop/remote-desktop-displays-win32.ts");
    let Ok(text) = std::fs::read_to_string(&ts) else {
        // Built outside the PPM repository: the vector alone keeps the two in step.
        return;
    };
    for line in [
        // id = device name; label = "Display N"; the WinDisc placeholder is dropped.
        "id: device,",
        r#"label: device.replace(/^\\\\\.\\DISPLAY/i, "Display "),"#,
        r"return /^(?:\\\\\.\\)?windisc$/i.test(deviceName);",
        // Repeated ids keep the first.
        "if (display && !monitors.some((entry) => entry.id === display.id)) monitors.push(display);",
        // Primary first, then device name with numbers compared by value.
        r#"monitors.sort((a, b) => Number(b.primary) - Number(a.primary) || a.id.localeCompare(b.id, "en", { numeric: true }));"#,
    ] {
        assert!(text.contains(line), "remote-desktop-displays-win32.ts no longer has:\n  {line}\nchange src/displays.rs (and displays.json) to match, or put it back");
    }
}
