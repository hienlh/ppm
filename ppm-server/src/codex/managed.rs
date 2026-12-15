//! A versioned, PPM-owned CLI. Never changes the user's global installation.
use std::{ffi::OsString, io, path::{Path, PathBuf}, process::Stdio, time::Duration};
use serde_json::Value;
use tokio::process::Command;

pub(crate) const DEFAULT_VERSION: &str = "0.177.4";
static INSTALL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) fn valid_pin(pin: &str) -> bool {
    if pin == "path" { return true; }
    let parts: Vec<_> = pin.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.len() <= 5 && p.bytes().all(|c| c.is_ascii_digit()))
        && parts.iter().map(|p| p.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>().as_slice() >= [0,177,4].as_slice()
}

pub(crate) async fn settings(s: &crate::Server) -> io::Result<Value> {
    crate::api::db(s.clone(), |db| Ok(crate::basic::settings_store::get(db, "ai")?.unwrap_or_default()))
        .await.map_err(|e| io::Error::other(e.1))
}

pub(crate) async fn resolve(s: &crate::Server) -> io::Result<OsString> {
    if std::env::var_os("PPM_RS_CODEX_CLI").is_some() { return super::cli::cli(); }
    let cfg = settings(s).await?;
    let pin = cfg["codex_cli_version"].as_str().unwrap_or(DEFAULT_VERSION);
    resolve_pin(&s.home, pin).await
}

pub(crate) async fn resolve_pin(home: &Path, pin: &str) -> io::Result<OsString> {
    if !valid_pin(pin) { return Err(io::Error::other("Invalid Codex CLI pin; use a version >=0.177.4 or path")); }
    if pin == "path" { return super::cli::cli(); }
    let root = home.join("provider-clis").join("codex").join(pin);
    let _lock = INSTALL.lock().await;
    if let Some(bin) = binary(&root) { return Ok(bin.into_os_string()); }
    std::fs::create_dir_all(root.parent().unwrap())?;
    let stage = tempfile::tempdir_in(root.parent().unwrap())?;
    let mut cmd = npm()?;
    cmd.args(["install", "--no-audit", "--no-fund", "--ignore-scripts", "--prefix"])
        .arg(stage.path()).arg(format!("@openai/codex@{pin}"))
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
    let result = tokio::time::timeout(Duration::from_secs(180), cmd.status()).await
        .map_err(|_| io::Error::other("Pinned Codex install timed out"))??;
    if !result.success() || binary(stage.path()).is_none() {
        return Err(io::Error::other("Could not install the pinned Codex CLI. Check npm/network or choose PATH rollback in Settings."));
    }
    // A separate process may have completed the same version while npm ran.
    if !root.exists() { std::fs::rename(stage.path(), &root)?; }
    binary(&root).map(PathBuf::into_os_string).ok_or_else(|| io::Error::other("Pinned Codex package has no executable"))
}

fn npm() -> io::Result<Command> {
    #[cfg(not(windows))]
    { Ok(Command::new("npm")) }
    #[cfg(windows)]
    {
        for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
            let script = dir.join("node_modules/npm/bin/npm-cli.js");
            if script.is_file() {
                let node = dir.join("node.exe");
                let mut cmd = Command::new(if node.is_file() { node } else { PathBuf::from("node.exe") });
                cmd.arg(script);
                return Ok(cmd);
            }
        }
        Err(io::Error::other("Node.js/npm is needed to install PPM's pinned Codex CLI"))
    }
}

fn binary(root: &Path) -> Option<PathBuf> {
    let arch = if cfg!(target_arch="aarch64") { "arm64" } else { "x64" };
    let cpu = if arch == "arm64" { "aarch64" } else { "x86_64" };
    let (os, target) = if cfg!(windows) { ("win32", format!("{cpu}-pc-windows-msvc")) }
        else if cfg!(target_os="macos") { ("darwin", format!("{cpu}-apple-darwin")) }
        else { ("linux", format!("{cpu}-unknown-linux-musl")) };
    let name = if cfg!(windows) { "codex.exe" } else { "codex" };
    let package = root.join("node_modules/@openai");
    [package.join(format!("codex-{os}-{arch}")), package.join("codex")].into_iter()
        .map(|p| p.join("vendor").join(&target).join("bin").join(name)).find(|p| p.is_file())
}

/// Generate the installed protocol rather than assuming every binary understands localAudio.
pub(crate) async fn audio_schema(cli: &std::ffi::OsStr, home: &Path) -> io::Result<bool> {
    let version = tokio::time::timeout(Duration::from_secs(10), Command::new(cli)
        .arg("--version").stdin(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true).output()).await
        .map_err(|_| io::Error::other("Codex version check timed out"))??;
    if !version.status.success() || !String::from_utf8_lossy(&version.stdout).split_whitespace()
        .any(|v| v != "path" && valid_pin(v)) { return Ok(false); }
    let dir = tempfile::tempdir_in(home)?;
    let status = tokio::time::timeout(Duration::from_secs(20), Command::new(cli)
        .args(["app-server", "generate-ts", "--out"]).arg(dir.path())
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true).status())
        .await.map_err(|_| io::Error::other("Codex protocol check timed out"))??;
    if !status.success() { return Ok(false); }
    let schema = std::fs::read_to_string(dir.path().join("v2/UserInput.ts"))?;
    Ok(schema.contains("\"localAudio\"") && schema.contains("path: string"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn pins_are_exact_versions_or_explicit_path_rollback() {
        for pin in ["0.177.4","0.178.0","1.0.0","path"] { assert!(super::valid_pin(pin)); }
        for pin in ["latest","0.163.0","0.177.3","../x","0.177.4;echo","0.177.4-beta","", "999999.1.1"] { assert!(!super::valid_pin(pin)); }
    }
}
