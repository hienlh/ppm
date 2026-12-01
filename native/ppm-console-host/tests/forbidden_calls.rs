//! Keeps the 26/11 rules true in the code itself (security design D8): the spike never moves a
//! session to the console, never turns a display on or off or changes a display mode, never writes
//! the registry or its own service configuration while running, never starts another program
//! besides its own worker, and never logs off, locks or shuts down the machine.
//!
//! The scripts get the same treatment: registry writes only in the two scripts that set and
//! restore `SoftwareSASGeneration`, start-mode changes only in the installer and
//! `set-start-mode.ps1`, and no service recovery actions anywhere.

use std::fs;
use std::path::{Path, PathBuf};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn files_under(dir: &Path, ext: &[&str], out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display())) {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files_under(&path, ext, out);
        } else if path.extension().and_then(|e| e.to_str()).map(|e| ext.contains(&e)).unwrap_or(false) {
            out.push(path);
        }
    }
}

/// Things the running service and worker must never call or reference.
const FORBIDDEN_IN_RUNTIME: &[&str] = &[
    // moving sessions
    "tscon", "WTSConnectSession", "WinStationConnect", "WTSDisconnectSession", "WTSLogoffSession",
    // displays and desktops
    "ChangeDisplaySettings", "SetDisplayConfig", "DisplayConfig", "SwitchDesktop", "CreateDesktop",
    "SetupDiCallClassInstaller", "SetupDiChangeState", "CM_Enable_DevNode", "CM_Disable_DevNode", "pnputil", "devcon",
    // registry and service configuration
    "Win32_System_Registry", "RegSetValue", "RegSetKeyValue", "RegCreateKey", "RegDeleteKey", "RegDeleteValue",
    "RegOpenKey", "SHSetValue", "ChangeServiceConfig", "reg add", "reg.exe",
    // other programs
    "std::process::Command", "Command::new", "ShellExecute", "CreateProcessW", "WinExec", "powershell", "cmd.exe",
    // power and session state
    "ExitWindowsEx", "InitiateSystemShutdown", "LockWorkStation", "SetSuspendState",
];

#[test]
fn runtime_code_never_touches_sessions_displays_registry_or_other_programs() {
    let mut files = Vec::new();
    files_under(&crate_dir().join("src"), &["rs"], &mut files);
    // Pages the exe embeds, when there are any (the viewer is now a separate signed package).
    if crate_dir().join("assets").is_dir() {
        files_under(&crate_dir().join("assets"), &["html", "js"], &mut files);
    }
    files.push(crate_dir().join("Cargo.toml"));
    assert!(files.len() > 20, "expected the whole crate, found {} files", files.len());
    let mut hits = Vec::new();
    for file in &files {
        let text = fs::read_to_string(file).unwrap().to_ascii_lowercase();
        for word in FORBIDDEN_IN_RUNTIME {
            if text.contains(&word.to_ascii_lowercase()) {
                hits.push(format!("{} mentions {word}", file.display()));
            }
        }
    }
    assert!(hits.is_empty(), "forbidden calls:\n{}", hits.join("\n"));
}

#[test]
fn the_only_program_the_service_starts_is_its_own_worker() {
    let session = fs::read_to_string(crate_dir().join("src/windows/session.rs")).unwrap();
    let calls = session.lines().filter(|l| l.contains("CreateProcessAsUserW(") && !l.contains("format!")).count();
    assert_eq!(calls, 1, "exactly one place starts a process");
    assert!(session.contains("\\\"{}\\\" worker {}"), "the worker is the spike's own exe with `worker`");
    let mut files = Vec::new();
    files_under(&crate_dir().join("src"), &["rs"], &mut files);
    for file in files.iter().filter(|f| !f.ends_with("session.rs")) {
        let text = fs::read_to_string(file).unwrap();
        assert!(!text.contains("CreateProcessAsUser"), "{} starts a process", file.display());
    }
}

fn scripts() -> Vec<(String, String)> {
    let mut files = Vec::new();
    files_under(&crate_dir().join("packaging"), &["ps1"], &mut files);
    assert!(files.len() >= 4, "install, uninstall, set-sas-policy, set-start-mode");
    files
        .iter()
        .map(|f| (f.file_name().unwrap().to_string_lossy().to_string(), fs::read_to_string(f).unwrap().to_ascii_lowercase()))
        .collect()
}

#[test]
fn scripts_change_only_what_they_record() {
    let never = ["tscon", "displayswitch", "changedisplaysettings", "set-displayresolution", "disable-pnpdevice", "enable-pnpdevice", "pnputil", "devcon", "sc.exe failure", "sc failure", "failureactions", "terminalservices", "fdenytsconnections", "teamviewer", "tailscale up", "tailscale set", "tailscale serve", "tailscale funnel", "stop-process -name", "taskkill"];
    let registry_writes = ["set-itemproperty", "new-itemproperty", "remove-itemproperty", "reg add", "reg delete", "new-item -path 'hklm", "new-item -path \"hklm"];
    let start_mode = ["-startuptype", "sc.exe config", "sc config"];
    for (name, text) in scripts() {
        for word in never {
            assert!(!text.contains(word), "{name} mentions {word}");
        }
        if !matches!(name.as_str(), "set-sas-policy.ps1" | "uninstall.ps1") {
            for word in registry_writes {
                assert!(!text.contains(word), "{name} writes the registry ({word})");
            }
        }
        if !matches!(name.as_str(), "install.ps1" | "set-start-mode.ps1") {
            for word in start_mode {
                assert!(!text.contains(word), "{name} changes the start mode ({word})");
            }
        }
    }
}

/// Windows PowerShell 5.1 leaves `$PSScriptRoot` empty while it evaluates `param()` defaults, which
/// broke the first real install (`Join-Path` got an empty path). Script folders are resolved in the body.
#[test]
fn no_script_reads_its_own_folder_in_a_parameter_default() {
    for (name, text) in scripts() {
        let Some(start) = text.find("param(") else { continue };
        let rest = &text[start..];
        let end = rest.find("\n)").or_else(|| rest.find(")\n")).unwrap_or(rest.len());
        let params = &rest[..end];
        for word in ["$psscriptroot", "$pscommandpath", "$myinvocation"] {
            assert!(!params.contains(word), "{name} uses {word} in param()");
        }
    }
}

#[test]
fn install_and_uninstall_offer_a_check_only_mode() {
    for (name, text) in scripts() {
        if name == "install.ps1" || name == "uninstall.ps1" {
            assert!(text.contains("[switch]$checkonly"), "{name} lacks -CheckOnly");
            let check = text.find("if ($checkonly)").expect("a CheckOnly branch");
            let first_change = ["new-item", "new-service", "sc.exe stop", "set-itemproperty", "remove-item -literalpath $installdir"]
                .iter()
                .filter_map(|w| text.find(w))
                .min()
                .unwrap_or(usize::MAX);
            assert!(check < first_change, "{name}: the CheckOnly exit must come before the first change");
        }
    }
}

/// People screenshot the installer's result to report it. The code gets its own screen, shown only
/// on Enter and wiped with Clear-Host before the summary they photograph is printed.
#[test]
fn the_access_code_is_wiped_before_the_summary_people_screenshot() {
    let install = scripts().into_iter().find(|(n, _)| n == "install.ps1").unwrap().1;
    let shown = install.find("write-host \"  $code\"").expect("the code is shown once");
    let before = &install[..shown];
    assert!(before.rfind("read-host").is_some() && before.rfind("clear-host").is_some(), "Enter, then a clean screen, before the code");
    let after = &install[shown..];
    let wipe = after.find("clear-host").expect("the screen is wiped after the code");
    assert!(after[..wipe].contains("read-host"), "the code stays until Enter");
    let summary = after.find("installed. the service is not running").expect("summary");
    assert!(summary > wipe, "the summary comes after the wipe");
    assert!(!after[summary..].contains("$code\""), "the summary never prints the code");
    assert_eq!(install.matches("$code\"").count(), 1, "the code is printed exactly once");
}

#[test]
fn the_installer_registers_a_manual_service_with_no_recovery() {
    let install = scripts().into_iter().find(|(n, _)| n == "install.ps1").unwrap().1;
    assert!(install.contains("-startuptype manual"));
    assert!(!install.contains("-startuptype automatic"));
    assert!(install.contains("install-record.json"));
}
