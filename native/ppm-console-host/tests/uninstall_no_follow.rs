//! The uninstall scripts delete folder trees with `Remove-TreeNoFollow` (console-host-common.ps1),
//! which must never follow a junction at any depth: Windows PowerShell 5.1's `Remove-Item -Recurse`
//! deletes what a junction points to, and the tunnel service may write inside tunnel-log\.
//! Run against the real Windows PowerShell 5.1, in a temporary folder of this test's own.

#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let mut n = [0u8; 8];
    getrandom::getrandom(&mut n).unwrap();
    let hex: String = n.iter().map(|b| format!("{b:02x}")).collect();
    let dir = std::env::temp_dir().join(format!("ppm-console-host-{name}-{hex}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn junction(link: &Path, target: &Path) {
    let ok = Command::new("cmd").args(["/c", "mklink", "/J"]).arg(link).arg(target).output().unwrap().status.success();
    assert!(ok, "mklink /J {} {}", link.display(), target.display());
}

#[test]
fn deleting_a_tree_never_follows_a_junction_at_any_depth() {
    let bait = scratch("bait");
    std::fs::write(bait.join("keep.txt"), b"must survive").unwrap();
    std::fs::create_dir_all(bait.join("inner")).unwrap();
    std::fs::write(bait.join("inner").join("keep2.txt"), b"must survive too").unwrap();

    let tree = scratch("tree");
    std::fs::create_dir_all(tree.join("a").join("b")).unwrap();
    std::fs::write(tree.join("a").join("b").join("log.txt"), b"x").unwrap();
    std::fs::write(tree.join("top.txt"), b"x").unwrap();
    // Deep inside, and at the top level as well.
    junction(&tree.join("a").join("b").join("junction"), &bait);
    junction(&tree.join("j2"), &bait);

    let common = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("packaging").join("windows").join("console-host-common.ps1");
    let script = format!(". '{}'; Remove-TreeNoFollow '{}'", common.display(), tree.display());
    let out = Command::new(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &script])
        .output()
        .unwrap();
    assert!(out.status.success(), "powershell: {}", String::from_utf8_lossy(&out.stderr));

    assert!(!tree.exists(), "the tree itself is gone");
    assert_eq!(std::fs::read(bait.join("keep.txt")).unwrap(), b"must survive", "what a junction pointed to is untouched");
    assert!(bait.join("inner").join("keep2.txt").exists());
    let _ = std::fs::remove_dir_all(&bait);
}
