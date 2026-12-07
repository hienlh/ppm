//! The PowerShell the helper runs: `helper.ps1` (SYSTEM tasks), `install.ps1` / `uninstall.ps1`
//! (elevated), the bootstrap `-EncodedCommand` carries and the unelevated launcher that asks for
//! elevation. Ports `install-script.ts`, `helper-script.ts`, `rescue-script.ts`, `rate-limit-script.ts`,
//! `vdd-scripts.ts`, `vdd-catalog.ts` and `virtual-display-safety-script.ts`.
//!
//! The text is TS's, byte for byte: what Windows runs and what the bootstrap pins by hash. The fixed
//! parts live in `ps/*.ps1`, where every value TS interpolated is a `%%NAME%%` placeholder filled here
//! (`tests/contracts/win-helper-trace.ts` records TS's output; the tests below rebuild it).
//!
//! Scripts written to disk are ASCII with no backtick: Windows PowerShell 5.1 reads a BOM-less file in
//! the system code page.

use super::paths::{rate_limit, HELPER_VERSION, PPM_HELPER_ACTIONS, RATE_LIMITS, RATE_WINDOW_MINUTES, RESCUE_MINUTES, TASK_FOLDER_NAME};
use super::ps_text::{is_user_sid, ps_quote};

// --- The pinned virtual display driver (`vdd-catalog.ts`) ---------------------------------------
//
// VirtualDrivers/Virtual-Display-Driver (MIT), an IddCx (user-mode) indirect display driver. The zip's
// SHA-256 matches GitHub's published digest, and the catalog and DLL carry a Valid Authenticode
// signature from SignPath Foundation. Updating it is a deliberate edit of every value here.

pub(crate) const VDD_VERSION: &str = "25.7.23";
pub(crate) const VDD_ZIP_URL: &str =
    "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/download/25.7.23/VirtualDisplayDriver-x86.Driver.Only.zip";
pub(crate) const VDD_ZIP_SHA256: &str = "e24210692b442b39af763536330ce78b423f19342b7a7792c26de3944e418b3a";
pub(crate) fn vdd_zip_name() -> String {
    format!("vdd-{VDD_VERSION}.zip")
}
const VDD_ZIP_FOLDER: &str = "VirtualDisplayDriver";
/// Every file in the zip's folder with its SHA-256, in TS's order.
const VDD_FILES: [(&str, &str); 4] = [
    ("MttVDD.dll", "c9ca837f57a98fbd43bc416a7f535a95843626e7759eaf85cf0cd7ce334dbb05"),
    ("MttVDD.inf", "550d211fe481e74dfe3f9d724ed78be48b3a9113405965d683d9373e8d672f5d"),
    ("mttvdd.cat", "08a0093fc9b2e32b287a6f8a77ca4de0a31830d29fc33d2b13a918dc859468f6"),
    ("vdd_settings.xml", "edb2501d6d5da17f66d15d4b97a6f4a3f0d8963165ac4a6a6259d95118288020"),
];
/// Files whose Authenticode signature is checked, and the exact signer they must carry.
const VDD_SIGNED_FILES: [&str; 2] = ["mttvdd.cat", "MttVDD.dll"];
const VDD_SIGNER_SUBJECT: &str = "CN=SignPath Foundation, O=SignPath Foundation, L=Lewes, S=Delaware, C=US";
const VDD_INF: &str = "MttVDD.inf";
const VDD_HARDWARE_ID: &str = "Root\\MttVDD";
const VDD_SETTINGS_KEY: &str = "HKLM:\\SOFTWARE\\MikeTheTech\\VirtualDisplayDriver";
/// `GUID_DEVCLASS_DISPLAY`.
const DISPLAY_CLASS_GUID: &str = "{4D36E968-E325-11CE-BFC1-08002BE10318}";

// --- Messages the scripts answer with --------------------------------------------------------------

/// What `DisplayOff` answers when it refuses. PPM keeps its marker and tries again later.
pub(crate) const KEPT_ON_MESSAGE: &str = "Kept on: someone is signed in at this PC's screen and the PC has no monitor of its own, \
so turning the virtual display off would leave that session with no screen at all.";
/// Why uninstall stopped before removing anything.
pub(crate) const NOT_REMOVED_MESSAGE: &str = "Nothing was removed: the virtual display is on and may be the only screen of the \
session signed in at this PC. Connect with Remote Desktop (RDP) first, or plug in a monitor, then remove again.";
const NOT_INSTALLED_MESSAGE: &str = "The virtual display driver is not installed.";
const SWITCHED_OFF: &str = "the virtual display was switched off";

// --- Exit codes and task security --------------------------------------------------------------------

pub(crate) const EXIT_OK: i32 = 0;
pub(crate) const EXIT_PAYLOAD_CHANGED: i32 = 10;
pub(crate) const EXIT_INSTALL_FAILED: i32 = 20;
/// The unelevated launcher's, when `Start-Process -Verb RunAs` threw (the prompt was declined, or
/// there was nobody to show it to). Windows' ERROR_CANCELLED.
pub(crate) const EXIT_ELEVATION_REFUSED: i32 = 1223;

/// SYSTEM and Administrators only: nobody else can read, start, change or delete the task.
pub(crate) const SYSTEM_ONLY_SDDL: &str = "D:P(A;;FA;;;SY)(A;;FA;;;BA)";

/// The tasks PPM itself starts also give the PPM user read + execute, and only that user.
pub(crate) fn user_task_sddl(user_sid: &str) -> Result<String, String> {
    if !is_user_sid(user_sid) {
        return Err("refusing a non-user SID".into());
    }
    Ok(format!("{SYSTEM_ONLY_SDDL}(A;;GRGX;;;{user_sid})"))
}

// --- Templates ---------------------------------------------------------------------------------------

const T_WTS: &str = include_str!("ps/wts.ps1");
const T_STATE_FILES: &str = include_str!("ps/state_files.ps1");
const T_SAFETY: &str = include_str!("ps/safety.ps1");
const T_FIND_DEVICES: &str = include_str!("ps/find_devices.ps1");
const T_RESCUE_WINDOW: &str = include_str!("ps/rescue_window.ps1");
const T_RATE_LIMIT: &str = include_str!("ps/rate_limit.ps1");
const T_REATTACH: &str = include_str!("ps/reattach.ps1");
const T_CONFIRM: &str = include_str!("ps/confirm.ps1");
const T_RESCUE: &str = include_str!("ps/rescue.ps1");
const T_DISPLAY_ON: &str = include_str!("ps/display_on.ps1");
const T_DISPLAY_OFF: &str = include_str!("ps/display_off.ps1");
const T_CREATE_DEVICE: &str = include_str!("ps/create_device.ps1");
const T_INSTALL_GUARDS: &str = include_str!("ps/install_guards.ps1");
const T_VDD_INSTALL: &str = include_str!("ps/vdd_install.ps1");
const T_VDD_UNINSTALL: &str = include_str!("ps/vdd_uninstall.ps1");
const T_HELPER: &str = include_str!("ps/helper.ps1");
const T_PRELUDE: &str = include_str!("ps/prelude.ps1");
const T_INSTALL: &str = include_str!("ps/install.ps1");
const T_UNINSTALL: &str = include_str!("ps/uninstall.ps1");
const T_BOOTSTRAP: &str = include_str!("ps/bootstrap.ps1");
const T_LAUNCHER: &str = include_str!("ps/launcher.ps1");

/// Replaces each `%%NAME%%` with its value. Every placeholder must be named, and every name must be
/// used: a template and its filler drifting apart is a bug, never a silent blank.
fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = template.to_string();
    for (name, value) in values {
        let key = format!("%%{name}%%");
        assert!(out.contains(&key), "template has no {key}");
        out = out.replace(&key, value);
    }
    assert!(!out.contains("%%"), "template left a placeholder unfilled");
    out
}

fn quoted_list<'a>(items: impl IntoIterator<Item = &'a str>) -> String {
    items.into_iter().map(ps_quote).collect::<Vec<_>>().join(", ")
}

/// The virtual display's own device(s), by the pinned hardware id.
pub(crate) fn find_devices() -> String {
    fill(T_FIND_DEVICES, &[("HARDWARE_ID", &ps_quote(VDD_HARDWARE_ID))])
}

/// `HARDWARE_MONITOR_QUERY` (`hardware-monitor-count.ts`): the helper's own functions, then the count.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn hardware_monitor_query() -> String {
    format!("$ErrorActionPreference = 'Stop'\n{T_SAFETY}\nGet-HardwareMonitorCount\n")
}

fn rescue_window() -> String {
    fill(T_RESCUE_WINDOW, &[
        ("RESCUE_MINUTES", &RESCUE_MINUTES.to_string()),
        ("TASK_FOLDER_NAME", TASK_FOLDER_NAME),
        ("FIND_DEVICES", &find_devices()),
    ])
}

fn rate_limit_script() -> String {
    let groups = RATE_LIMITS.iter().map(|(g, _)| format!("'{g}'")).collect::<Vec<_>>().join(", ");
    fill(T_RATE_LIMIT, &[("RATE_WINDOW", &RATE_WINDOW_MINUTES.to_string()), ("GROUPS", &groups)])
}

/// One `switch` branch of `helper.ps1`, calling a function defined in `body`.
pub(crate) struct ActionScript {
    pub action: &'static str,
    pub body: String,
    pub call: &'static str,
}

pub(crate) fn reattach_action() -> ActionScript {
    ActionScript {
        action: "Reattach",
        call: "Invoke-Reattach",
        body: fill(T_REATTACH, &[("REATTACH_LIMIT", &rate_limit("reattach").to_string())]),
    }
}

pub(crate) fn confirm_action() -> ActionScript {
    ActionScript { action: "Confirm", call: "Invoke-Confirm", body: T_CONFIRM.to_string() }
}

pub(crate) fn rescue_action() -> ActionScript {
    ActionScript { action: "Rescue", call: "Invoke-Rescue", body: T_RESCUE.to_string() }
}

pub(crate) fn display_on_action() -> ActionScript {
    ActionScript {
        action: "DisplayOn",
        call: "Invoke-DisplayOn",
        body: fill(T_DISPLAY_ON, &[("FIND_DEVICES", &find_devices()), ("NOT_INSTALLED", &ps_quote(NOT_INSTALLED_MESSAGE))]),
    }
}

/// Refuses whenever the display is the only one the console session has.
pub(crate) fn display_off_action() -> ActionScript {
    ActionScript {
        action: "DisplayOff",
        call: "Invoke-DisplayOff",
        body: fill(T_DISPLAY_OFF, &[
            ("FIND_DEVICES", &find_devices()),
            ("NOT_INSTALLED", &ps_quote(NOT_INSTALLED_MESSAGE)),
            ("KEPT_ON", &ps_quote(KEPT_ON_MESSAGE)),
            ("DISPLAY_LIMIT", &rate_limit("display").to_string()),
            ("SWITCHED", &ps_quote(SWITCHED_OFF)),
        ]),
    }
}

/// Install and uninstall turn the display off too, under `DisplayOff`'s rule.
fn vdd_install_guards() -> String {
    fill(T_INSTALL_GUARDS, &[
        ("WTS", T_WTS),
        ("SAFETY", T_SAFETY),
        ("FIND_DEVICES", &find_devices()),
        ("NOT_REMOVED", &ps_quote(NOT_REMOVED_MESSAGE)),
    ])
}

/// Installs the pinned driver inside `install.ps1`: every file matched to its hash, exactly that file
/// set, the pinned signer, settings pointed into Program Files, the new device left disabled.
pub(crate) fn vdd_install_steps() -> String {
    let expected = VDD_FILES.iter().map(|(n, s)| format!("{} = {}", ps_quote(n), ps_quote(s))).collect::<Vec<_>>().join("; ");
    fill(T_VDD_INSTALL, &[
        ("GUARDS", &vdd_install_guards()),
        ("VDD_VERSION", VDD_VERSION),
        ("ZIP_FOLDER", &ps_quote(VDD_ZIP_FOLDER)),
        ("FIND_DEVICES", &find_devices()),
        ("EXPECTED", &expected),
        ("SIGNED", &quoted_list(VDD_SIGNED_FILES)),
        ("SIGNER", &ps_quote(VDD_SIGNER_SUBJECT)),
        ("SETTINGS_KEY", &ps_quote(VDD_SETTINGS_KEY)),
        ("INF", &ps_quote(VDD_INF)),
        ("CREATE_DEVICE", T_CREATE_DEVICE),
        ("HARDWARE_ID", &ps_quote(VDD_HARDWARE_ID)),
        ("CLASS_GUID", &ps_quote(DISPLAY_CLASS_GUID)),
        ("VDD_VERSION_Q", &ps_quote(VDD_VERSION)),
    ])
}

/// Removes the driver inside `uninstall.ps1`, only if PPM added it.
pub(crate) fn vdd_uninstall_steps() -> String {
    fill(T_VDD_UNINSTALL, &[
        ("GUARDS", &vdd_install_guards()),
        ("FIND_DEVICES", &find_devices()),
        ("HARDWARE_ID", &ps_quote(VDD_HARDWARE_ID)),
        ("SETTINGS_KEY", &ps_quote(VDD_SETTINGS_KEY)),
    ])
}

/// `helper.ps1`, with the PPM user's SID written into it.
pub(crate) fn build_helper_script(user_sid: &str, actions: &[ActionScript]) -> Result<String, String> {
    if !is_user_sid(user_sid) {
        return Err("refusing to build the helper for a non-user SID".into());
    }
    let names = quoted_list(actions.iter().map(|a| a.action));
    let branches = actions.iter().map(|a| format!("    {} {{ $r = {} }}", ps_quote(a.action), a.call)).collect::<Vec<_>>().join("\n");
    let bodies = actions.iter().map(|a| a.body.as_str()).collect::<Vec<_>>().join("\n");
    Ok(fill(T_HELPER, &[
        ("VERSION", &HELPER_VERSION.to_string()),
        ("NAMES", &names),
        ("SID", &ps_quote(user_sid)),
        ("STATE_FILES", T_STATE_FILES),
        ("WTS", T_WTS),
        ("SAFETY", T_SAFETY),
        ("RESCUE_WINDOW", &rescue_window()),
        ("RATE_LIMIT", &rate_limit_script()),
        ("BODIES", &bodies),
        ("BRANCHES", &branches),
    ]))
}

fn prelude() -> String {
    fill(T_PRELUDE, &[("TASK_FOLDER_NAME", TASK_FOLDER_NAME)])
}

pub(crate) fn build_install_script(user_sid: &str, actions: &[&str], extra_steps: &str) -> Result<String, String> {
    if !is_user_sid(user_sid) {
        return Err("refusing to install for a non-user SID".into());
    }
    let user_actions = quoted_list(actions.iter().copied().filter(|a| PPM_HELPER_ACTIONS.contains(a)));
    Ok(fill(T_INSTALL, &[
        ("VERSION", &HELPER_VERSION.to_string()),
        ("PRELUDE", &prelude()),
        ("SID", &ps_quote(user_sid)),
        ("EXTRA", extra_steps),
        ("ACTIONS", &quoted_list(actions.iter().copied())),
        ("USER_ACTIONS", &user_actions),
        ("SYSTEM_SDDL", &ps_quote(SYSTEM_ONLY_SDDL)),
        ("USER_SDDL", &ps_quote(&user_task_sddl(user_sid)?)),
    ]))
}

pub(crate) fn build_uninstall_script(actions: &[&str], extra_steps: &str) -> String {
    fill(T_UNINSTALL, &[
        ("VERSION", &HELPER_VERSION.to_string()),
        ("PRELUDE", &prelude()),
        ("EXTRA", extra_steps),
        ("ACTIONS", &quoted_list(actions.iter().copied())),
    ])
}

/// A file PPM staged for the elevated side, and the hash that side checks the bytes it reads against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StagedPayload {
    /// The PowerShell variable the verified bytes land in, e.g. `HelperBytes`.
    pub variable: String,
    pub path: String,
    pub sha256: String,
}

/// The script `-EncodedCommand` carries: reads every payload once, checks the hash of those very
/// bytes, then runs the installer or uninstaller from them, never from the file again.
pub(crate) fn build_bootstrap(payloads: &[StagedPayload], script: &StagedPayload) -> Result<String, String> {
    let mut reads = Vec::new();
    for p in payloads.iter().chain(std::iter::once(script)) {
        let var_ok = p.variable.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) && p.variable.chars().all(|c| c.is_ascii_alphanumeric());
        if !var_ok {
            return Err(format!("bad payload variable {}", p.variable));
        }
        if p.sha256.len() != 64 || !p.sha256.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
            return Err(format!("bad sha256 for {}", p.variable));
        }
        reads.push(format!("  ${} = Read-Verified {} {}", p.variable, ps_quote(&p.path), ps_quote(&p.sha256)));
    }
    Ok(fill(T_BOOTSTRAP, &[
        ("READS", &reads.join("\n")),
        ("EXIT_PAYLOAD_CHANGED", &EXIT_PAYLOAD_CHANGED.to_string()),
        ("EXIT_OK", &EXIT_OK.to_string()),
        ("EXIT_INSTALL_FAILED", &EXIT_INSTALL_FAILED.to_string()),
        ("SCRIPT_VAR", &script.variable),
    ]))
}

/// The unelevated launcher: asks for elevation and waits, so PPM gets the bootstrap's exit code.
pub(crate) fn build_elevation_launcher(powershell_exe: &str, encoded_bootstrap: &str) -> Result<String, String> {
    if encoded_bootstrap.is_empty() || !encoded_bootstrap.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'=') {
        return Err("bootstrap must be base64".into());
    }
    let args = format!("-NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand {encoded_bootstrap}");
    Ok(fill(T_LAUNCHER, &[
        ("EXE", &ps_quote(powershell_exe)),
        ("ARGS", &ps_quote(&args)),
        ("EXIT_ELEVATION_REFUSED", &EXIT_ELEVATION_REFUSED.to_string()),
    ]))
}
