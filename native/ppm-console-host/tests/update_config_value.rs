//! `update.ps1 -Relay on|off` (and `-Codec`) change one field of config.json through
//! `Set-ConfigValue` (console-host-common.ps1) and keep every other field; the service must read the
//! result. Run against the real Windows PowerShell 5.1, on a config file in a temporary folder.

#![cfg(windows)]

use ppm_console_host::config::SpikeConfig;
use std::path::PathBuf;
use std::process::Command;

const POWERSHELL: &str = r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe";

fn scripts() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("packaging").join("windows")
}

fn powershell(script: &str) -> String {
    let out = Command::new(POWERSHELL).args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script]).output().unwrap();
    assert!(out.status.success(), "powershell: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn setting_the_relay_keeps_every_other_field_and_the_service_reads_it() {
    let mut n = [0u8; 8];
    getrandom::getrandom(&mut n).unwrap();
    let hex: String = n.iter().map(|b| format!("{b:02x}")).collect();
    let dir = std::env::temp_dir().join(format!("ppm-console-host-config-{hex}"));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("config.json");
    std::fs::write(&file, r#"{"version":1,"installedAt":10,"mode":"real","codec":"jpeg","port":8444}"#).unwrap();
    let common = scripts().join("console-host-common.ps1");

    let set = |value: &str| powershell(&format!(". '{}'; Set-ConfigValue '{}' 'relay' {value}", common.display(), file.display()));
    set("$false");
    let cfg = SpikeConfig::parse(std::fs::read_to_string(&file).unwrap().trim_start_matches('\u{feff}')).unwrap();
    assert!(!cfg.relay, "off");
    let text = std::fs::read_to_string(&file).unwrap();
    for kept in ["\"codec\":  \"jpeg\"", "\"mode\":  \"real\"", "\"port\":  8444", "\"installedAt\":  10"] {
        assert!(text.contains(kept), "{kept} kept: {text}");
    }
    set("$true");
    let cfg = SpikeConfig::parse(std::fs::read_to_string(&file).unwrap().trim_start_matches('\u{feff}')).unwrap();
    assert!(cfg.relay, "on again");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The scripts parse: a typo in a branch nobody runs here would otherwise show only on the machine.
#[test]
fn the_packaging_scripts_parse() {
    for name in ["update.ps1", "install.ps1", "uninstall.ps1", "console-host-common.ps1"] {
        let path = scripts().join(name);
        let errors = powershell(&format!(
            "$e = $null; [void][System.Management.Automation.Language.Parser]::ParseFile('{}', [ref]$null, [ref]$e); $e.Count",
            path.display()
        ));
        assert_eq!(errors.trim(), "0", "{name} has parse errors");
    }
}
