//! Keeps the 26/11 rules true in the code itself (security design D8): the spike never moves a
//! session to the console, never turns a display on or off or changes a display mode, never writes
//! the registry or its own service configuration while running, never starts another program
//! besides its own worker, and never logs off or shuts down the machine. It locks the console only
//! when a viewer asks (`lock`), from one function: the owner's decision of 02/12 (security design
//! D8), held by `the_lock_exception_is_one_call_in_one_function`.
//!
//! The scripts get the same treatment: registry writes only of `SoftwareSASGeneration`, only in the scripts that set or restore it
//! set or restored, start-mode changes only in the installers and `set-start-mode.ps1`, and service recovery
//! actions only for the real install (`-Real`, an owner decision), in one shared helper.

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
        // The launcher starts the installed core; `the_launcher_starts_only_an_installed_core` holds it to that.
        let is_launcher = file.ends_with("src/windows/launcher.rs") || file.ends_with("src\\windows\\launcher.rs");
        for word in FORBIDDEN_IN_RUNTIME {
            if is_launcher && matches!(*word, "std::process::Command" | "Command::new") {
                continue;
            }
            // Held to one call in one function by `lock_exception_holds` below, file by file.
            if *word == "LockWorkStation" {
                if let Err(e) = lock_exception_holds(file, &fs::read_to_string(file).unwrap()) {
                    hits.push(e);
                }
                continue;
            }
            if text.contains(&word.to_ascii_lowercase()) {
                hits.push(format!("{} mentions {word}", file.display()));
            }
        }
    }
    assert!(hits.is_empty(), "forbidden calls:\n{}", hits.join("\n"));
}

/// `LockWorkStation` stays forbidden everywhere but `src/windows/desktop.rs`, where it is declared
/// once and called exactly once, inside `pub fn lock_workstation` (the owner allowed the viewer's
/// Lock button on 02/12; security design D8). The name appears nowhere else, not even in comments.
fn lock_exception_holds(file: &Path, text: &str) -> Result<(), String> {
    const NAME: &str = "lockworkstation";
    let lower = text.to_ascii_lowercase();
    let mentions = lower.matches(NAME).count();
    let is_desktop = file.ends_with("src/windows/desktop.rs") || file.ends_with("src\\windows\\desktop.rs");
    if !is_desktop {
        return if mentions == 0 { Ok(()) } else { Err(format!("{} mentions LockWorkStation (only desktop.rs may)", file.display())) };
    }
    let declared = text.matches("fn LockWorkStation() -> i32;").count();
    let calls = text.matches("LockWorkStation()").count() - declared;
    if mentions != 2 || declared != 1 || calls != 1 {
        return Err(format!("{}: LockWorkStation must be declared once and called once (mentions {mentions}, declared {declared}, called {calls})", file.display()));
    }
    // The one call sits inside `lock_workstation`, before the next function starts.
    let start = text.find("pub fn lock_workstation(").ok_or_else(|| format!("{}: no lock_workstation", file.display()))?;
    let body = &text[start..];
    let end = body[1..].find("\nfn ").into_iter().chain(body[1..].find("\npub fn ")).chain(body[1..].find("\n#[")).min().map(|i| i + 1).unwrap_or(body.len());
    let call_at = text.rfind("LockWorkStation()").unwrap();
    if call_at < start || call_at >= start + end {
        return Err(format!("{}: LockWorkStation is called outside lock_workstation", file.display()));
    }
    Ok(())
}

#[test]
fn the_lock_exception_is_one_call_in_one_function() {
    let desktop = crate_dir().join("src").join("windows").join("desktop.rs");
    assert_eq!(lock_exception_holds(&desktop, &fs::read_to_string(&desktop).unwrap()), Ok(()), "the real file");
    let decl = "extern \"system\" {\n    fn LockWorkStation() -> i32;\n}\n";
    let good = format!("{decl}pub fn lock_workstation() -> Result<(), String> {{\n    if unsafe {{ LockWorkStation() }} != 0 {{ Ok(()) }} else {{ Err(String::new()) }}\n}}\n");
    assert_eq!(lock_exception_holds(&desktop, &good), Ok(()));
    // Called from another function of desktop.rs: refused.
    let elsewhere = format!("{decl}pub fn lock_workstation() -> Result<(), String> {{\n    Ok(())\n}}\nfn sneaky() {{\n    unsafe {{ LockWorkStation() }};\n}}\n");
    assert!(lock_exception_holds(&desktop, &elsewhere).is_err(), "a call outside lock_workstation");
    // Called twice: refused.
    let twice = good.replace("Err(String::new())", "{ unsafe { LockWorkStation() }; Err(String::new()) }");
    assert!(lock_exception_holds(&desktop, &twice).is_err(), "a second call");
    // Any other file, even a comment: refused.
    let other = crate_dir().join("src").join("windows").join("worker.rs");
    assert!(lock_exception_holds(&other, "// calls LockWorkStation\n").is_err(), "another file");
    assert_eq!(lock_exception_holds(&other, "fn nothing() {}\n"), Ok(()));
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

/// The launcher (security design D15) is the one other place that starts a program: exactly one
/// `Command::new`, of an installed core from `core\<version>\` (a version, never a free path), with
/// the single argument `launched` and no shell. Nothing else in the crate uses `std::process`.
#[test]
fn the_launcher_starts_only_an_installed_core() {
    let launcher = fs::read_to_string(crate_dir().join("src/windows/launcher.rs")).unwrap();
    assert_eq!(launcher.matches("Command::new(").count(), 1, "one place starts a program");
    assert!(launcher.contains(r#"Command::new(exe).arg("launched")"#), "the core, with `launched` only");
    assert!(launcher.contains(r#"program_dir.join("core").join(version).join(CORE_EXE)"#), "from core\\<version>\\");
    assert!(launcher.contains("compare_versions(version, \"0.0.0\")?"), "a version, never a path");
    let mut files = Vec::new();
    files_under(&crate_dir().join("src"), &["rs"], &mut files);
    for file in files.iter().filter(|f| !f.ends_with("launcher.rs")) {
        let text = fs::read_to_string(file).unwrap();
        assert!(!text.contains("std::process::Command") && !text.contains("Command::new"), "{} starts a program", file.display());
    }
}

/// Every PowerShell script under `packaging/`, named relative to it (`spike/install.ps1`,
/// `windows/install.ps1`), lower-cased.
fn scripts() -> Vec<(String, String)> {
    let root = crate_dir().join("packaging");
    let mut files = Vec::new();
    files_under(&root, &["ps1"], &mut files);
    files
        .iter()
        .map(|f| {
            let rel = f.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
            (rel, fs::read_to_string(f).unwrap().to_ascii_lowercase())
        })
        .collect()
}

fn script(name: &str) -> String {
    scripts().into_iter().find(|(n, _)| n == name).unwrap_or_else(|| panic!("{name} is missing")).1
}

/// The spike scripts (the time-limited test build) and the real install's scripts.
const SPIKE: &[&str] = &["windows/spike/install.ps1", "windows/spike/uninstall.ps1", "windows/spike/set-sas-policy.ps1", "windows/spike/set-start-mode.ps1"];
const REAL: &[&str] = &["windows/install.ps1", "windows/update.ps1", "windows/uninstall.ps1", "windows/set-sas-policy.ps1", "windows/console-host-common.ps1", "windows/tunnel-common.ps1", "windows/tunnel-install.ps1", "windows/set-tunnel.ps1", "windows/tunnel-uninstall.ps1"];

#[test]
fn every_script_is_one_of_the_known_ones() {
    let names: Vec<String> = scripts().into_iter().map(|(n, _)| n).collect();
    for n in &names {
        assert!(SPIKE.contains(&n.as_str()) || REAL.contains(&n.as_str()), "unknown script {n}: add it to SPIKE or REAL and to these rules");
    }
    for n in SPIKE.iter().chain(REAL) {
        assert!(names.iter().any(|x| x == n), "{n} is missing");
    }
}

#[test]
fn scripts_change_only_what_they_record() {
    let never = ["tscon", "displayswitch", "changedisplaysettings", "set-displayresolution", "disable-pnpdevice", "enable-pnpdevice", "pnputil", "devcon", "terminalservices", "fdenytsconnections", "teamviewer", "tailscale up", "tailscale set", "tailscale serve", "tailscale funnel", "stop-process -name", "taskkill"];
    let recovery = ["sc.exe failure", "sc failure", "sc.exe --% failure", "failureactions", "failureflag"];
    let registry_writes = ["set-itemproperty", "new-itemproperty", "remove-itemproperty", "reg add", "reg delete", "new-item -path 'hklm", "new-item -path \"hklm"];
    let start_mode = ["-startuptype", "sc.exe config", "sc config"];
    for (name, text) in scripts() {
        for word in never {
            assert!(!text.contains(word), "{name} mentions {word}");
        }
        // Restart-after-failure belongs to the real install only, set and held off in one place.
        if name != "windows/console-host-common.ps1" {
            for word in recovery {
                assert!(!text.contains(word), "{name} touches service recovery ({word})");
            }
        }
        // Registry writes: only SoftwareSASGeneration, only where it is set or restored.
        // The real installer never writes the registry: Ctrl+Alt+Del is a step (and a card) of its own.
        let may_write_registry = matches!(name.as_str(), "windows/spike/set-sas-policy.ps1" | "windows/spike/uninstall.ps1" | "windows/uninstall.ps1" | "windows/set-sas-policy.ps1");
        for line in text.lines() {
            for word in registry_writes {
                if line.contains(word) {
                    assert!(may_write_registry, "{name} writes the registry ({word})");
                    assert!(line.contains("softwaresasgeneration"), "{name} writes a registry value other than SoftwareSASGeneration: {line}");
                }
            }
        }
        // The tunnel door's service is created Manual and starts with Windows only while a door is set
        // up: set-tunnel.ps1 switches it to Automatic and -Clear back to Manual.
        if !matches!(name.as_str(), "windows/spike/install.ps1" | "windows/install.ps1" | "windows/spike/set-start-mode.ps1" | "windows/tunnel-install.ps1" | "windows/set-tunnel.ps1") {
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
fn installers_updaters_and_uninstallers_offer_a_check_only_mode() {
    for name in ["windows/spike/install.ps1", "windows/spike/uninstall.ps1", "windows/install.ps1", "windows/update.ps1", "windows/uninstall.ps1", "windows/set-sas-policy.ps1", "windows/tunnel-install.ps1", "windows/set-tunnel.ps1", "windows/tunnel-uninstall.ps1"] {
        let text = script(name);
        assert!(text.contains("[switch]$checkonly"), "{name} lacks -CheckOnly");
        let check = text.find("if ($checkonly) {").expect("a CheckOnly branch");
        let first_change = ["new-item", "new-adminonlydirectory", "new-service", "sc.exe stop", "stop-consolehost", "suspend-servicerecovery", "set-itemproperty", "move-item", "copy-item", "remove-item -literalpath $installdir"]
            .iter()
            .filter_map(|w| text.find(w))
            .min()
            .unwrap_or(usize::MAX);
        assert!(check < first_change, "{name}: the CheckOnly exit must come before the first change");
    }
}

/// People screenshot the installer's result to report it. The code gets its own screen, shown only
/// on Enter and wiped with Clear-Host before the summary they photograph is printed.
#[test]
fn the_spike_access_code_is_wiped_before_the_summary_people_screenshot() {
    let install = script("windows/spike/install.ps1");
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

/// The same rule for the real install's enrollment codes: shown in `Show-EnrollCodes` between an
/// Enter and a cleared screen, and the installer's summary comes after it and never names a code.
#[test]
fn enrollment_codes_are_wiped_before_the_summary_people_screenshot() {
    let common = script("windows/console-host-common.ps1");
    let body = &common[common.find("function show-enrollcodes").expect("Show-EnrollCodes")..];
    let body = &body[..body.find("\nfunction ").unwrap_or(body.len())];
    let shown = body.find("-f $code").expect("the code is shown");
    assert!(body[..shown].contains("read-host") && body[..shown].contains("clear-screen"), "Enter, then a clean screen, before the code");
    let after = &body[shown..];
    let wipe = after.find("clear-screen").expect("the screen is wiped after the code");
    assert!(after[..wipe].contains("read-host"), "the code stays until Enter");
    assert_eq!(common.matches("-f $code").count(), 1, "the code is printed exactly once");
    let install = script("windows/install.ps1");
    let codes = install.find("show-enrollcodes").expect("the installer shows the codes");
    let summary = install.find("installed ppm console host").expect("summary");
    assert!(summary > codes, "the summary comes after the codes");
    // `$code` as a whole variable name (`$codec` is the picture codec, something else).
    let names_code = install.match_indices("$code").any(|(i, _)| !install[i + 5..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_'));
    assert!(!names_code, "the installer itself never handles a code");
}

#[test]
fn the_spike_installer_registers_a_manual_service_with_no_recovery() {
    let install = script("windows/spike/install.ps1");
    assert!(install.contains("-startuptype manual"));
    assert!(!install.contains("-startuptype automatic"));
    assert!(install.contains("install-record.json"));
}

/// A test install stays Manual with no restart-after-failure; only `-Real` makes it start with
/// Windows and restart, and the recovery change is recorded before it is made.
#[test]
fn only_a_real_install_starts_with_windows_and_restarts_after_failure() {
    let install = script("windows/install.ps1");
    assert!(install.contains("$startmode = if ($real) { 'automatic' } else { 'manual' }"));
    assert!(install.contains("-startuptype $startmode"));
    assert!(!install.contains("-startuptype automatic") && !install.contains("-startuptype 'automatic'"));
    let recovery = install.find("set-servicerecovery").expect("a real install sets recovery");
    let guard = install[..recovery].rfind("if ($real) {").expect("recovery only behind -Real");
    let recorded = install[guard..recovery].find("$state.recovery = $true").expect("recorded first");
    assert!(install[guard..recovery][recorded..].contains("save-record"), "the record is saved before the change");
    assert!(script("windows/console-host-common.ps1").contains("install-record.json"));
}