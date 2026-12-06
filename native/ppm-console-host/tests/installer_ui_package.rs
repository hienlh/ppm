//! The installer's viewer package check (`Test-UiPackage`) and copy (`Copy-UiPackage`) in
//! console-host-common.ps1, run against the real Windows PowerShell 5.1 by
//! `tests/packaging/test-ui-package.ps1`: the release signature beside the manifest is allowed under
//! its exact name only, anything else unlisted is still refused, and the copy leaves the signature
//! behind. The script works in temporary folders of its own and only reads the repository's `ui\`.

#![cfg(windows)]

use std::path::PathBuf;
use std::process::Command;

#[test]
fn the_installer_accepts_exactly_the_release_signature_and_never_copies_it() {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("packaging").join("test-ui-package.ps1");
    let out = Command::new(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text}\n{}", String::from_utf8_lossy(&out.stderr));
    assert!(text.contains("all checks passed") && !text.contains("[FAIL]"), "{text}");
}
